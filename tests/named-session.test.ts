import { afterEach, describe, expect, it } from "vitest";
import { mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawn } from "node:child_process";
import { cleanupDistBuild, ensureDist } from "./fixtures/ensure-dist.mjs";
import { createNamedSession, newOrResumeNamedSession, deliverNamedSession } from "../src/named-session.js";
import { outcomeOf } from "../src/automation/project-launch-dispatch.js";
import { agentRelayEnvelope } from "../src/agent-relay-envelope.js";
import { getHumanStopStore } from "../src/human-stop-store.js";
import { toolDefinitions } from "../src/mcp-tools/definitions.js";
import { handleCreateSession, handleNewOrResume, handleDeliver, handleResumeAgent } from "../src/mcp-tools/handlers.js";
import type { AgentSession, CreateSessionOptions, HarnessAdapter, SendMessageOptions } from "../src/types/index.js";

const cleanups: string[] = [];

afterEach(async () => {
  cleanupDistBuild();
  await Promise.all(cleanups.splice(0).map((path) => rm(path, { recursive: true, force: true })));
});

async function workspace(): Promise<string> {
  const path = await mkdtemp(join(tmpdir(), "agent-herder-named-session-"));
  cleanups.push(path);
  return realpath(path);
}

function session(id: string, title: string, cwd: string, harness: "opencode" | "codex" | "fast-agent" = "opencode"): AgentSession {
  return {
    id,
    harness,
    status: "idle",
    title,
    cwd,
    lastActivity: new Date().toISOString(),
    needsPermission: false,
  };
}

function fakeAdapter(harness: "opencode" | "codex" | "fast-agent", initial: AgentSession[] = []) {
  const sessions = [...initial];
  const deliveries: Array<{ id: string; options: SendMessageOptions }> = [];
  const creationOptions: CreateSessionOptions[] = [];
  let creates = 0;
  let failDelivery = false;
  let unknownAdmission = false;
  let admittedFailure = false;
  let nextDeliveryError = "delivery failed";
  const modelChanges: Array<{ id: string; model: string }> = [];
  const adapter: HarnessAdapter = {
    type: harness,
    name: `Fake ${harness}`,
    async init() {},
    async listSessions() { return [...sessions]; },
    async getSession(id) { return sessions.find((item) => item.id === id) || null; },
    async createSession(options: CreateSessionOptions) {
      creates += 1;
      creationOptions.push(options);
      await new Promise((resolve) => setTimeout(resolve, 5));
      const created = session(`${harness}-${creates}`, options.name, options.cwd, harness);
      sessions.push(created);
      return created;
    },
    async sendMessage(id, options) {
      deliveries.push({ id, options });
      if (failDelivery) {
        failDelivery = false;
        return admittedFailure
          ? { ok: false, admitted: true, nonRetryable: true, error: nextDeliveryError }
          : unknownAdmission
          ? { ok: false, admissionUnknown: true, nonRetryable: true, error: "admission unknown" }
          : { ok: false, error: nextDeliveryError };
      }
      return { ok: true };
    },
    async changeModel(id, model) { modelChanges.push({ id, model }); return { ok: true }; },
    async stopSession() { return { ok: true }; },
    async respondPermission() { return { ok: true }; },
    async setPermissions() { return { ok: true }; },
  };
  return {
    adapter,
    sessions,
    deliveries,
    modelChanges,
    creationOptions,
    creates: () => creates,
    failNextDelivery: () => { failDelivery = true; },
    failNextDeliveryWithError: (error: string) => { failDelivery = true; nextDeliveryError = error; },
    failNextDeliveryWithUnknownAdmission: () => { failDelivery = true; unknownAdmission = true; },
    failNextDeliveryAfterAdmission: (error: string) => { failDelivery = true; admittedFailure = true; nextDeliveryError = error; },
  };
}

describe("named session creation and reuse", () => {

  it("uses the native turn model on an existing named Codex session", async () => {
    const cwd = await workspace();
    const existing = {...session("existing", "review", cwd, "codex"), model: "gpt-6.2-astra"};
    const fake = fakeAdapter("codex", [existing]);
    Object.assign(fake.adapter, {validateTurnModel: async () => {}});
    fake.adapter.changeModel = async () => ({ok:false,error:"Requested model was not confirmed by Codex"});
    const result = await deliverNamedSession(new Map([["codex",fake.adapter]]), {
      harness:"codex", name:"review", cwd, message:"Run the next turn", model:"gpt-6.2-sol", activation:"always",
    });
    expect(result).toMatchObject({ok:true,sessionId:existing.id,created:false});
    expect(fake.deliveries).toMatchObject([{id:existing.id,options:{model:"gpt-6.2-sol"}}]);
  });

  it.each(["create", "resume", "deliver"] as const)("preserves created but unverified session in %s without a prompt", async (entry) => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    fake.adapter.createSession = async () => { throw Object.assign(new Error("created with wrong cwd"), { code: "OPENCODE_CREATED_UNVERIFIED", sessionId: "ses_wrong" }); };
    const adapters = new Map([["opencode", fake.adapter]]);
    const request = { harness:"opencode", name:`cwd-unverified-${entry}`, cwd, message:"no tools" };
    const result = entry === "create" ? await createNamedSession(adapters, request) : entry === "resume" ? await newOrResumeNamedSession(adapters, request) : await deliverNamedSession(adapters, request);
    expect(result).toMatchObject({ok:false,created:true,sessionId:"ses_wrong",delivery:"admission_unknown",admissionUnknown:true,nonRetryable:true});
    expect(outcomeOf(result)).toBe("admission_unknown");
    expect(fake.deliveries).toHaveLength(0);
  });
  it("rechecks source HumanStop atomically at native admission after a stale preflight result", async () => {
    const cwd = await workspace();
    const stopPath = join(await workspace(), "human-stop.json");
    const previousPath = process.env.AGENT_HERDER_HUMAN_STOP_STORE;
    process.env.AGENT_HERDER_HUMAN_STOP_STORE = stopPath;
    const source = session("source-1", "original source", cwd);
    const fake = fakeAdapter("opencode", [source]);
    const store = getHumanStopStore();
    const originalAnyHeld = store.anyHeld;
    let checks = 0;
    store.anyHeld = async (sources) => {
      const observed = await originalAnyHeld.call(store, sources);
      checks += 1;
      if (checks === 3) {
        await store.hold({ harness: "opencode", id: "source-1" }, {
          id: "human-stop-after-preflight", at: new Date().toISOString(), reason: "explicit human stop",
        });
      }
      return observed;
    };
    try {
      const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
        harness: "opencode", name: "child-repair", cwd, message: "repair", inputId: "child-repair-1",
        sourceSessions: [{ harness: "opencode", sessionId: "source-1" }],
      });
      expect(result).toMatchObject({ ok: false, delivery: "not_attempted" });
      expect(result.error).toContain("явно остановлен");
      expect(fake.deliveries).toHaveLength(0);
      expect(checks).toBe(3);
    } finally {
      store.anyHeld = originalAnyHeld;
      if (previousPath === undefined) delete process.env.AGENT_HERDER_HUMAN_STOP_STORE;
      else process.env.AGENT_HERDER_HUMAN_STOP_STORE = previousPath;
    }
  });

  it("allows native HumanStop reads and generated-prompt writes inside the admission fence", async () => {
    const cwd = await workspace();
    const stopPath = join(await workspace(), "human-stop-reentrant.json");
    const previousPath = process.env.AGENT_HERDER_HUMAN_STOP_STORE;
    process.env.AGENT_HERDER_HUMAN_STOP_STORE = stopPath;
    const source = session("source-reentrant", "original source", cwd);
    const fake = fakeAdapter("opencode", [source]);
    fake.adapter.sendMessage = async (id, options) => {
      const store = getHumanStopStore();
      expect(await store.isHeld("opencode", "source-reentrant")).toBe(false);
      await store.rememberGeneratedPrompt("opencode", id, options.message, options.inputId);
      return { ok: true };
    };
    try {
      const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
        harness: "opencode", name: "reentrant-repair", cwd, message: "repair", inputId: "reentrant-repair-1",
        sourceSessions: [{ harness: "opencode", sessionId: "source-reentrant" }],
      });
      expect(result).toMatchObject({ ok: true, delivery: "completed" });
      const stored = JSON.parse(await readFile(stopPath, "utf8")) as { generatedInputs?: Array<{ id: string }> };
      expect(stored.generatedInputs?.map(({ id }) => id)).toContain("opencode-1");
    } finally {
      if (previousPath === undefined) delete process.env.AGENT_HERDER_HUMAN_STOP_STORE;
      else process.env.AGENT_HERDER_HUMAN_STOP_STORE = previousPath;
    }
  });

  it("does not alias a source session ID from another host to a local session", async () => {
    const cwd = await workspace();
    const stopPath = join(await workspace(), "human-stop-host.json");
    const previousPath = process.env.AGENT_HERDER_HUMAN_STOP_STORE;
    const previousHost = process.env.NOTICEPLACE_MESH_HOST_ID;
    process.env.AGENT_HERDER_HUMAN_STOP_STORE = stopPath;
    process.env.NOTICEPLACE_MESH_HOST_ID = "server-44";
    const fake = fakeAdapter("opencode", [session("shared-id", "local alias", cwd)]);
    try {
      const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
        harness: "opencode", name: "remote-source-repair", cwd, message: "repair", inputId: "remote-source-1",
        sourceSessions: [{ harness: "opencode", sessionId: "shared-id", hostId: "server-100" }],
      });
      expect(result).toMatchObject({ ok: false, delivery: "not_attempted" });
      expect(result.error).toContain("другому");
      expect(fake.creates()).toBe(0);
      expect(fake.deliveries).toHaveLength(0);
    } finally {
      if (previousPath === undefined) delete process.env.AGENT_HERDER_HUMAN_STOP_STORE;
      else process.env.AGENT_HERDER_HUMAN_STOP_STORE = previousPath;
      if (previousHost === undefined) delete process.env.NOTICEPLACE_MESH_HOST_ID;
      else process.env.NOTICEPLACE_MESH_HOST_ID = previousHost;
    }
  });

  it("switches to an explicitly allowed fallback after a definite quota rejection and retries the same input once", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    fake.failNextDeliveryWithError("GLM 5.3 Flash HTTP 429 provider code 1310 quota exhausted");
    const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
      harness: "opencode", name: "quota-fallback", cwd, model: "omniroute/zc/glm-5.3-flash",
      fallbackModels: ["omniroute/minimax-combo-m3.1"], message: "work", inputId: "quota-fallback-input",
    });
    expect(fake.modelChanges).toEqual([
      { id: "opencode-1", model: "omniroute/zc/glm-5.3-flash" },
      { id: "opencode-1", model: "omniroute/minimax-combo-m3.1" },
    ]);
    expect(fake.deliveries).toHaveLength(2);
    expect(fake.deliveries.map((delivery) => delivery.options.inputId)).toEqual(["quota-fallback-input", "quota-fallback-input"]);
    expect(result).toMatchObject({ ok: true, model: "omniroute/minimax-combo-m3.1", requestedModel: "omniroute/zc/glm-5.3-flash", fallbackFrom: "omniroute/zc/glm-5.3-flash" });
  });

  it("switches on generic HTTP 429 but never retries an unknown or admitted delivery", async () => {
    {
      const cwd = await workspace();
      const fake = fakeAdapter("opencode");
      fake.failNextDeliveryWithError("HTTP 429 rate limited");
      const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
        harness: "opencode", name: `quota-safe-${cleanups.length}`, cwd, model: "glm", fallbackModels: ["minimax"], message: "work",
      });
      expect(result).toMatchObject({ ok: true, model: "minimax", fallbackFrom: "glm" });
      expect(fake.modelChanges.map(({ model }) => model)).toEqual(["glm", "minimax"]);
      expect(fake.deliveries).toHaveLength(2);
      expect(fake.deliveries.map(({ options }) => options.inputId)).toEqual([fake.deliveries[0]?.options.inputId, fake.deliveries[0]?.options.inputId]);
    }

    for (const failure of ["quota 1310 but admission unknown", "quota 1310 admitted"]) {
      const cwd = await workspace();
      const fake = fakeAdapter("opencode");
      if (failure.includes("unknown")) fake.failNextDeliveryWithUnknownAdmission();
      else if (failure.includes("admitted")) fake.failNextDeliveryAfterAdmission(failure);
      else fake.failNextDeliveryWithError(failure);
      const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
        harness: "opencode", name: `quota-safe-${cleanups.length}`, cwd, model: "glm", fallbackModels: ["minimax"], message: "work",
      });
      expect(result.ok).toBe(false);
      expect(fake.modelChanges).toHaveLength(1); // initial model selection only
      expect(fake.deliveries).toHaveLength(1);
    }
  });

  it.each(["omniroute/zc/glm-5.3-flash", "zai-coding-plan/glm-5.3-flash", "opencode/glm-5.3-flash"])("uses the configured MiniMax fallback for OpenCode GLM Flash route %s when none is supplied", async (model) => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    fake.failNextDeliveryWithError("HTTP 429 too many requests");
    const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
      harness: "opencode", name: "glm-default-fallback", cwd, model, message: "work",
    });
    expect(result).toMatchObject({ ok: true, model: "omniroute/minimax-combo-m3.1", fallbackFrom: model });
    expect(fake.deliveries).toHaveLength(2);
  });

  it("creates and reuses the exact Fast Agent named session through MCP handlers", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("fast-agent");
    const adapters = new Map([["fast-agent", fake.adapter]]);
    const created = JSON.parse(await handleNewOrResume(adapters, {
      harness: "fast-agent", name: "api-worker", cwd, message: "first", mode: "queue",
    }));
    const resumed = JSON.parse(await handleNewOrResume(adapters, {
      harness: "fast-agent", name: "api-worker", cwd, message: "second", mode: "sync",
    }));
    expect(created).toMatchObject({ ok: true, created: true, sessionId: "fast-agent-1", delivery: "accepted" });
    expect(resumed).toMatchObject({ ok: true, created: false, sessionId: "fast-agent-1", delivery: "completed" });
    expect(fake.creates()).toBe(1);
    expect(fake.deliveries.map(({ id, options }) => [id, options.queue])).toEqual([["fast-agent-1", true], ["fast-agent-1", false]]);
  });

  it("serializes find-or-create across two Agent Herder processes", async () => {
    const cwd = await workspace();
    const storePath = join(cwd, "sessions.json");
    const lockDir = join(cwd, "locks");
    await writeFile(storePath, "[]");
    const fixture = join(process.cwd(), "tests/fixtures/named-session-process.mjs");
    // The fixture runs in a second process and therefore imports the built module.
    const modulePath = ensureDist("named-session.js");

    const run = (message: string) => new Promise<Record<string, unknown>>((resolve, reject) => {
      const child = spawn(process.execPath, [fixture, storePath, cwd, message, modulePath], {
        env: { ...process.env, AGENT_HERDER_LOCK_DIR: lockDir },
        stdio: ["ignore", "pipe", "pipe"],
      });
      let stdout = "";
      let stderr = "";
      child.stdout.setEncoding("utf8").on("data", (chunk) => { stdout += chunk; });
      child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr += chunk; });
      child.on("error", reject);
      child.on("exit", (code, signal) => {
        if (code !== 0) return reject(new Error(`fixture exited ${code}, signal ${signal}: ${stderr}`));
        resolve(JSON.parse(stdout));
      });
    });

    const [first, second] = await Promise.all([run("disk 95%"), run("disk 96%")]);
    const sessions = JSON.parse(await readFile(storePath, "utf8"));
    expect(sessions).toHaveLength(1);
    expect(first.sessionId).toBe("session-1");
    expect(second.sessionId).toBe("session-1");
    expect([first.created, second.created].sort()).toEqual([false, true]);
  }, 120_000);

  it("keeps create_session and new_or_resume in the MCP contract", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    const adapters = new Map([["opencode", fake.adapter]]);
    expect(toolDefinitions.map((tool) => tool.name)).toEqual(expect.arrayContaining(["create_session", "new_or_resume"]));

    const created = JSON.parse(await handleCreateSession(adapters, { harness: "opencode", name: "manual_100", cwd }));
    const resumed = JSON.parse(await handleNewOrResume(adapters, {
      harness: "opencode",
      name: "manual_100",
      cwd,
      message: "continue",
      mode: "queue",
    }));
    expect(created).toMatchObject({ ok: true, created: true, sessionId: "opencode-1" });
    expect(resumed).toMatchObject({ ok: true, created: false, sessionId: "opencode-1", delivery: "accepted" });
  });

  it("requests full native access on every unattended named creation path", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    const adapters = new Map([["opencode", fake.adapter]]);
    await createNamedSession(adapters, { harness: "opencode", name: "created", cwd });
    await newOrResumeNamedSession(adapters, { harness: "opencode", name: "resumed", cwd, message: "task" });
    await deliverNamedSession(adapters, { harness: "opencode", name: "delivered", cwd, message: "task" });
    expect(fake.creationOptions).toHaveLength(3);
    expect(fake.creationOptions.every((options) => options.fullAccess === true)).toBe(true);
    await newOrResumeNamedSession(adapters, { harness: "opencode", name: "created", cwd, message: "new task" });
    expect(fake.creationOptions).toHaveLength(3);
  });

  it("rejects a relative CWD before adapter work", async () => {
    const fake = fakeAdapter("opencode");
    await expect(createNamedSession(new Map([["opencode", fake.adapter]]), {
      harness: "opencode",
      name: "repair_100",
      cwd: "relative/project",
    })).rejects.toThrow("cwd must be an absolute path");
    expect(fake.creates()).toBe(0);
  });

  it("releases the in-process queue when cross-process lock acquisition fails", async () => {
    const cwd = await workspace();
    const invalidLockRoot = join(cwd, "not-a-directory");
    await writeFile(invalidLockRoot, "file");
    const fake = fakeAdapter("opencode");
    const adapters = new Map([["opencode", fake.adapter]]);
    const previousLockDir = process.env.AGENT_HERDER_LOCK_DIR;
    try {
      process.env.AGENT_HERDER_LOCK_DIR = invalidLockRoot;
      await expect(createNamedSession(adapters, { harness: "opencode", name: "repair_100", cwd })).rejects.toThrow();

      process.env.AGENT_HERDER_LOCK_DIR = join(cwd, "valid-locks");
      await expect(createNamedSession(adapters, { harness: "opencode", name: "repair_100", cwd })).resolves.toMatchObject({
        ok: true,
        created: true,
        sessionId: "opencode-1",
      });
    } finally {
      if (previousLockDir === undefined) delete process.env.AGENT_HERDER_LOCK_DIR;
      else process.env.AGENT_HERDER_LOCK_DIR = previousLockDir;
    }
  });

  it("creates a named session with a canonical CWD", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");

    const result = await createNamedSession(new Map([["opencode", fake.adapter]]), {
      harness: "opencode",
      name: "repair_100",
      cwd,
    });

    expect(result).toEqual({ ok: true, created: true, alreadyExisted: false, ready: true, sessionId: "opencode-1", harness: "opencode", name: "repair_100", cwd });
  });

  it("scopes native session discovery to the requested CWD before creating", async () => {
    const cwd = await workspace();
    const existing = session("existing", "repair_100", cwd);
    const fake = fakeAdapter("opencode", [existing]);
    const listRequests: Array<string | undefined> = [];
    const listAll = fake.adapter.listSessions.bind(fake.adapter);
    fake.adapter.listSessions = async (options?: { cwd?: string }) => {
      listRequests.push(options?.cwd);
      return options?.cwd === cwd ? listAll() : [];
    };

    const result = await newOrResumeNamedSession(new Map([["opencode", fake.adapter]]), {
      harness: "opencode",
      name: "repair_100",
      cwd,
      message: "disk 95%",
      mode: "queue",
    });

    expect(listRequests).toEqual([cwd]);
    expect(fake.creates()).toBe(0);
    expect(result).toMatchObject({ ok: true, created: false, sessionId: "existing", delivery: "accepted" });
  });

  it("serializes concurrent calls, creates once, and delivers every message", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    const adapters = new Map([["opencode", fake.adapter]]);

    const [first, second] = await Promise.all([
      newOrResumeNamedSession(adapters, { harness: "opencode", name: "repair_100", cwd, message: "disk 95%", mode: "queue" }),
      newOrResumeNamedSession(adapters, { harness: "opencode", name: "repair_100", cwd, message: "disk 96%", mode: "queue" }),
    ]);

    expect(fake.creates()).toBe(1);
    expect([first.created, second.created].sort()).toEqual([false, true]);
    expect(first).toMatchObject({ ok: true, sessionId: "opencode-1", delivery: "accepted" });
    expect(second).toMatchObject({ ok: true, sessionId: "opencode-1", delivery: "accepted" });
    expect(fake.deliveries.map((item) => item.options.message).sort()).toEqual([agentRelayEnvelope("disk 95%"), agentRelayEnvelope("disk 96%")]);
  });

  it("reuses a just-created session while provider discovery is eventually consistent", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    fake.adapter.findNamedSessions = async () => [];
    const adapters = new Map([["opencode", fake.adapter]]);

    const first = await newOrResumeNamedSession(adapters, { harness: "opencode", name: "eventual-index", cwd, message: "first", mode: "queue" });
    const second = await newOrResumeNamedSession(adapters, { harness: "opencode", name: "eventual-index", cwd, message: "second", mode: "queue" });

    expect(fake.creates()).toBe(1);
    expect(first).toMatchObject({ created: true, sessionId: "opencode-1" });
    expect(second).toMatchObject({ created: false, sessionId: "opencode-1" });
  });

  it("fails closed on duplicate exact identities before delivery", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("codex", [session("one", "repair_100", cwd, "codex"), session("two", "repair_100", cwd, "codex")]);

    const result = await newOrResumeNamedSession(new Map([["codex", fake.adapter]]), {
      harness: "codex",
      name: "repair_100",
      cwd,
      message: "disk full",
      mode: "sync",
    });

    expect(result).toMatchObject({ ok: false, created: false, delivery: "not_attempted" });
    expect(result.error).toContain("Ambiguous named session");
    expect(fake.deliveries).toHaveLength(0);
  });

  it("preserves an unknown admission so a fallback cannot start a second executor", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("codex");
    fake.failNextDeliveryWithUnknownAdmission();

    const result = await newOrResumeNamedSession(new Map([["codex", fake.adapter]]), {
      harness: "codex",
      name: "repair_unknown",
      cwd,
      message: "disk full",
      mode: "sync",
    });

    expect(result).toMatchObject({
      ok: false, delivery: "failed", nonRetryable: true, admissionUnknown: true, error: "admission unknown",
    });
    // An unknown admission is not an admitted one and must not look like one.
    expect(result.admitted).toBeUndefined();
  });

  it("preserves the created session id when delivery fails", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("codex");
    fake.failNextDelivery();

    const result = await newOrResumeNamedSession(new Map([["codex", fake.adapter]]), {
      harness: "codex",
      name: "repair_100",
      cwd,
      message: "disk full",
      mode: "sync",
    });

    expect(result).toMatchObject({ ok: false, created: true, sessionId: "codex-1", delivery: "failed", error: "delivery failed" });
  });

  it("reuses the admitted-failed named session without creating or sending again", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("codex");
    let sends = 0;
    fake.adapter.sendMessage = async () => {
      sends += 1;
      return { ok: false, admitted: true, nonRetryable: true, error: "native named turn failed" };
    };
    const request = { harness: "codex", name: "repair_once", cwd, message: "same handoff", mode: "queue" as const };

    const first = await newOrResumeNamedSession(new Map([["codex", fake.adapter]]), request);
    const second = await newOrResumeNamedSession(new Map([["codex", fake.adapter]]), request);

    expect(first).toMatchObject({ ok: false, created: true, sessionId: "codex-1", delivery: "accepted_failed", admitted: true, nonRetryable: true });
    expect(second).toEqual(first);
    expect(fake.creates()).toBe(1);
    expect(sends).toBe(1);
  });
  it("uses adapter exact-name lookup when available", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("codex");
    let listCalls = 0;
    let exactCalls = 0;
    fake.adapter.listSessions = async () => { listCalls += 1; return []; };
    fake.adapter.findNamedSessions = async (name, requestedCwd) => {
      exactCalls += 1;
      expect(name).toBe("repair_100");
      expect(requestedCwd).toBe(cwd);
      return [];
    };

    const result = await newOrResumeNamedSession(new Map([["codex", fake.adapter]]), {
      harness: "codex", name: "repair_100", cwd, message: "probe", mode: "queue",
    });

    expect(result).toMatchObject({ ok: true, created: true, delivery: "accepted" });
    expect(exactCalls).toBe(1);
    expect(listCalls).toBe(0);
  });

  it("deliver if_running skips an inactive session without waking it", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode", [session("existing", "worker", cwd)]);
    const result = await deliverNamedSession(new Map([["opencode", fake.adapter]]), {
      harness: "opencode", name: "worker", cwd, message: "FYI", activation: "if_running", create: "never", mode: "queue",
    });
    expect(result).toMatchObject({ ok: true, created: false, sessionId: "existing", sessionStatus: "idle", delivery: "skipped_inactive", activated: false });
    expect(fake.deliveries).toHaveLength(0);
  });

  it("reports an admitted but unconfirmed direct delivery without retrying it", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode", [session("existing", "worker", cwd)]);
    let sends = 0;
    fake.adapter.sendMessage = async () => {
      sends += 1;
      return { ok: true, pending: true };
    };

    const result = JSON.parse(await handleDeliver(new Map([["opencode", fake.adapter]]), {
      sessionId: "existing",
      harness: "opencode",
      message: "continue exactly once",
      activation: "always",
      mode: "queue",
    }));

    expect(result).toMatchObject({
      ok: true,
      sessionId: "existing",
      delivery: "accepted_unconfirmed",
      activated: false,
    });
    expect(sends).toBe(1);
  });

  it("reports an admitted native failure without retrying or claiming activation", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode", [session("existing", "worker", cwd)]);
    let sends = 0;
    fake.adapter.sendMessage = async () => {
      sends += 1;
      return { ok: false, admitted: true, nonRetryable: true, error: "native turn failed" };
    };

    const result = JSON.parse(await handleDeliver(new Map([["opencode", fake.adapter]]), {
      sessionId: "existing",
      harness: "opencode",
      message: "continue exactly once",
      activation: "always",
      mode: "queue",
    }));

    expect(result).toMatchObject({
      ok: false,
      sessionId: "existing",
      delivery: "accepted_failed",
      activated: false,
      admitted: true,
      nonRetryable: true,
      error: "native turn failed",
    });
    expect(sends).toBe(1);
  });

  it("deduplicates the same admitted-failed named delivery on a later call", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    let sends = 0;
    fake.adapter.sendMessage = async () => {
      sends += 1;
      return { ok: false, admitted: true, nonRetryable: true, error: "native named delivery failed" };
    };
    const request = {
      harness: "opencode", name: "worker_once", cwd, message: "same delivery",
      activation: "always" as const, mode: "queue" as const,
    };

    const first = await deliverNamedSession(new Map([["opencode", fake.adapter]]), request);
    const second = await deliverNamedSession(new Map([["opencode", fake.adapter]]), request);

    expect(first).toMatchObject({ ok: false, created: true, delivery: "accepted_failed", activated: false, admitted: true, nonRetryable: true });
    expect(second).toEqual(first);
    expect(fake.creates()).toBe(1);
    expect(sends).toBe(1);
  });

  it("does not report an admitted failed resume as successful", async () => {
    const cwd = await workspace();
    const target = session("existing", "worker", cwd);
    const fake = fakeAdapter("opencode", [target]);
    fake.adapter.resumeSession = async () => ({ ok: true });
    fake.adapter.sendMessage = async () => ({ ok: false, admitted: true, nonRetryable: true, error: "native resume turn failed" });

    const result = await handleResumeAgent(new Map([["opencode", fake.adapter]]), {
      sessionId: target.id,
      harness: "opencode",
      message: "continue",
    });

    expect(result).toContain("native turn failed");
    expect(result).toContain("will not be retried");
    expect(result).not.toContain("Resumed agent");
  });

  it("deliver create=never returns not_found instead of creating", async () => {
    const cwd = await workspace();
    const fake = fakeAdapter("opencode");
    const result = JSON.parse(await handleDeliver(new Map([["opencode", fake.adapter]]), {
      harness: "opencode", name: "missing", cwd, message: "hello", create: "never", activation: "always", mode: "queue",
    }));
    expect(result).toMatchObject({ ok: false, created: false, delivery: "not_found", activated: false });
    expect(fake.creates()).toBe(0);
  });

});
