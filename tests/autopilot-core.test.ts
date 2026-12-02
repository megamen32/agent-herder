import { mkdtemp, rm, unlink, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  createAutopilotCore,
  createNoticePlacePayload,
  createNoticePlaceSink,
  createOpenAICompatibleJudge,
  drainPendingNotices,
  loadReceiptStore,
  persistReceiptStore,
  readBoundedEvidence,
  type AutopilotDecision,
  type StopHookInput,
} from "../src/autopilot/index.js";
import { ChoiceRegistry } from "../src/autopilot/choice-registry.js";
import { acquireLock, forceUnlock, isAllSessionsOptIn } from "../src/autopilot-hook.js";

const baseInput: StopHookInput = {
  hook_event_name: "Stop",
  session_id: "session-1",
  cwd: "/workspace/app",
  turn_id: "turn-7",
  last_assistant_message: "Need to check one more thing.",
  transcript_path: null,
  stop_hook_active: false,
};

afterEach(() => {
  vi.restoreAllMocks();
});

describe("autopilot core", () => {
  it("retries a failed choice card after reload with the same registry request and payload", async () => {
    const root = await mkdtemp(join(tmpdir(), "autopilot-choice-retry-"));
    try {
      const registry = new ChoiceRegistry(join(root, "choices.json"));
      const judge = { decide: vi.fn(async () => ({ kind: "choice", choices: [
        { choiceId: "red", label: "Красный", nextGoal: "Confirm red" },
        { choiceId: "blue", label: "Синий", nextGoal: "Confirm blue" },
      ] } satisfies AutopilotDecision)) };
      const sink = { send: vi.fn(async () => { if (sink.send.mock.calls.length === 1) throw new Error("offline"); }) };
      const options = { judge, notify: sink, allowSessions: new Set(["session-1"]), choiceRegistry: registry, maxContinuationsPerSession: 3 };
      const receipts = new Map();
      await createAutopilotCore({ ...options, receiptStore: receipts }).handleStop(baseInput);
      const path = join(root, "receipts.json");
      await persistReceiptStore(path, receipts);
      await createAutopilotCore({ ...options, receiptStore: await loadReceiptStore(path) }).handleStop({ ...baseInput, last_assistant_message: "Different preview" });
      expect(judge.decide).toHaveBeenCalledTimes(1);
      expect(sink.send).toHaveBeenCalledTimes(2);
      expect(sink.send.mock.calls[1]).toEqual(sink.send.mock.calls[0]);
      expect(await registry.list()).toHaveLength(1);
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("keeps a terminal choice across disk reload and changed Stop evidence", async () => {
    const root = await mkdtemp(join(tmpdir(), "autopilot-choice-reload-"));
    try {
      const path = join(root, "receipts.json");
      const registry = new ChoiceRegistry(join(root, "choices.json"));
      const judge = { decide: vi.fn(async () => ({ kind: "choice", choices: [
        { choiceId: "red", label: "Красный", nextGoal: "Confirm red" },
        { choiceId: "blue", label: "Синий", nextGoal: "Confirm blue" },
      ] } satisfies AutopilotDecision)) };
      const sink = { send: vi.fn(async () => undefined) };
      const options = { judge, notify: sink, allowSessions: new Set(["session-1"]), choiceRegistry: registry, maxContinuationsPerSession: 3 };
      const receipts = new Map();
      await createAutopilotCore({ ...options, receiptStore: receipts }).handleStop(baseInput);
      await persistReceiptStore(path, receipts);
      const reloaded = await loadReceiptStore(path);
      expect([...reloaded.values()]).toEqual([{ kind: "choice" }]);
      await createAutopilotCore({ ...options, receiptStore: reloaded }).handleStop({ ...baseInput, last_assistant_message: "Different final preview" });
      expect(judge.decide).toHaveBeenCalledTimes(1);
      expect(sink.send).toHaveBeenCalledTimes(1);
      expect(await registry.list()).toHaveLength(1);
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("retries the original terminal notice after changed evidence without another judge call", async () => {
    const judge = { decide: vi.fn(async () => ({ kind: "done", summary: "finished", notify: true } satisfies AutopilotDecision)) };
    const sink = { send: vi.fn(async () => { if (sink.send.mock.calls.length === 1) throw new Error("offline"); }) };
    const core = createAutopilotCore({ judge, notify: sink, receiptStore: new Map(), allowSessions: new Set(["session-1"]), maxContinuationsPerSession: 3 });
    await core.handleStop(baseInput);
    await core.handleStop({ ...baseInput, last_assistant_message: "new preview", stop_hook_active: true });
    expect(judge.decide).toHaveBeenCalledTimes(1);
    expect(sink.send).toHaveBeenCalledTimes(2);
    expect(sink.send.mock.calls[1]).toEqual(sink.send.mock.calls[0]);
  });

  it("serializes overlapping different-evidence Stop calls for one turn", async () => {
    let release!: (value: unknown) => void;
    const judge = { decide: vi.fn(() => new Promise(resolve => { release = resolve; })) };
    const core = createAutopilotCore({ judge, notify: { send: vi.fn(async () => undefined) }, receiptStore: new Map(), allowSessions: new Set(["session-1"]), maxContinuationsPerSession: 3 });
    const first = core.handleStop(baseInput);
    await vi.waitFor(() => expect(judge.decide).toHaveBeenCalledTimes(1));
    await expect(core.handleStop({ ...baseInput, last_assistant_message: "changed" })).resolves.toEqual({});
    release({ kind: "done", summary: "complete", notify: false });
    await first;
    expect(judge.decide).toHaveBeenCalledTimes(1);
  });

  it("filters generated boards before context truncation in judge and JSONL evidence only", async () => {
    const root = await mkdtemp(join(tmpdir(), "autopilot-board-"));
    try {
      const board = '<agent-herder-coordination board="test">\nActive coordination notes from other agents in this workspace (test). Respect path ownership. If a note conflicts with your task, use Agent Herder send_message to contact its author before editing.\n' + "FOREIGN_WORK ".repeat(1500) + "</agent-herder-coordination>\n\n";
      const prompt = board + "Ответь ОЧЕРЕДЬ ПРОШЛА и заверши. Уведомление не требуется.";
      const path = join(root, "transcript.jsonl");
      await writeFile(path, JSON.stringify({ payload: { type: "user_message", message: prompt } }));
      const input = { ...baseInput, last_user_message: prompt, transcript_path: path };
      const judge = { decide: vi.fn(async () => ({ kind: "done", summary: "finished", notify: false } satisfies AutopilotDecision)) };
      const core = createAutopilotCore({ judge, notify: { send: vi.fn(async () => undefined) }, receiptStore: new Map(), allowSessions: new Set(["session-1"]), maxContinuationsPerSession: 3 });
      await core.handleStop(input);
      const projection = (judge.decide.mock.calls[0] as unknown as [{ hook: StopHookInput; evidence: string }])[0];
      expect(projection.hook.last_user_message).toBe("Ответь ОЧЕРЕДЬ ПРОШЛА и заверши. Уведомление не требуется.");
      expect(projection.evidence).not.toContain("FOREIGN_WORK");
      expect(projection.evidence).toContain("ОЧЕРЕДЬ ПРОШЛА");
      expect(input.last_user_message).toBe(prompt);
      expect(await readBoundedEvidence(path, baseInput.last_assistant_message)).toContain("FOREIGN_WORK");
      for (const [index, literal] of [
        '<agent-herder-coordination board="test">Literal task</agent-herder-coordination>',
        'Explain this code: <agent-herder-coordination board="test">literal</agent-herder-coordination>',
        board.slice(0, 500),
      ].entries()) {
        await core.handleStop({ ...baseInput, turn_id: `literal-${index}`, last_user_message: literal });
        const last = judge.decide.mock.calls.at(-1) as unknown as [{ hook: StopHookInput }];
        expect(last[0].hook.last_user_message).toBe(literal);
      }
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("re-judges each new Stop iteration in one Codex turn and deduplicates an exact replay", async () => {
    const decisions: AutopilotDecision[] = [
      { kind: "continue", nextGoal: "Find the failing endpoint" },
      { kind: "continue", nextGoal: "Verify the repaired endpoint" },
      { kind: "done", summary: "The endpoint is repaired", notify: true },
    ];
    const judge = { decide: vi.fn(async () => decisions.shift()!) };
    const sink = { send: vi.fn(async () => undefined) };
    const core = createAutopilotCore({
      judge,
      notify: sink,
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 3,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({ decision: "block", reason: "Find the failing endpoint" });
    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    const secondStop = { ...baseInput, stop_hook_active: true, last_assistant_message: "The endpoint was found but is not repaired." };
    await expect(core.handleStop(secondStop)).resolves.toEqual({ decision: "block", reason: "Verify the repaired endpoint" });
    await expect(core.handleStop(secondStop)).resolves.toEqual({});
    await expect(core.handleStop({ ...secondStop, last_assistant_message: "The repair and focused verification are complete." })).resolves.toEqual({});

    expect(judge.decide).toHaveBeenCalledTimes(3);
    expect(sink.send).toHaveBeenCalledTimes(1);
    expect(sink.send).toHaveBeenCalledWith(expect.objectContaining({
      title: "Agent Herder: Codex завершил работу",
      dedup_key: "agent-herder:done:session-1:turn-7",
      correlation_id: "session-1/turn-7",
    }));
  });

  it("rejects malformed judge output", async () => {
    const core = createAutopilotCore({
      judge: { decide: vi.fn(async () => ({ kind: "continue" } as unknown as AutopilotDecision)) },
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).rejects.toThrow("Malformed judge decision");
  });

  it("builds a human notification payload with stable dedup and correlation fields", async () => {
    const sink = { send: vi.fn(async () => undefined) };
    const core = createAutopilotCore({
      judge: { decide: vi.fn(async () => ({ kind: "human", title: "Need approval", body: "Please review the blocked path", severity: "high" } satisfies AutopilotDecision)) },
      notify: sink,
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    const result = await core.handleStop(baseInput);
    expect(result).toEqual({});
    expect(sink.send).toHaveBeenCalledTimes(1);
    expect(sink.send.mock.calls[0]?.[0]).toEqual(expect.objectContaining({
      dedup_key: "agent-herder:human:session-1:turn-7",
      correlation_id: "session-1/turn-7",
    }));
  });

  it("fails closed when the session continuation budget is exhausted", async () => {
    const sink = { send: vi.fn(async () => undefined) };
    const core = createAutopilotCore({
      judge: { decide: vi.fn(async () => ({ kind: "continue", nextGoal: "more" } satisfies AutopilotDecision)) },
      notify: sink,
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 0,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    expect(sink.send).toHaveBeenCalledWith(expect.objectContaining({
      title: expect.stringContaining("лимит автопродолжений"),
      body: expect.stringContaining("more"),
    }));
  });

  it("rejects disallowed sessions before touching the judge", async () => {
    const judge = { decide: vi.fn(async () => ({ kind: "done", summary: "ok", notify: false } satisfies AutopilotDecision)) };
    const core = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["other-session"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    expect(judge.decide).not.toHaveBeenCalled();
  });

  it("ignores an unarmed session by default and accepts it only with the all-session opt-in", async () => {
    const judge = {
      decide: vi.fn(async () => ({
        kind: "continue",
        nextGoal: "Continue this exact Codex session",
      } satisfies AutopilotDecision)),
    };
    const defaultCore = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });
    const allSessionCore = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(),
      allowAllSessions: isAllSessionsOptIn({ AGENT_HERDER_AUTOPILOT_ALL_SESSIONS: "1" }),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(defaultCore.handleStop(baseInput)).resolves.toEqual({});
    await expect(allSessionCore.handleStop({ ...baseInput, turn_id: "turn-all-session" })).resolves.toEqual({
      decision: "block",
      reason: "Continue this exact Codex session",
    });
    expect(isAllSessionsOptIn({})).toBe(false);
    expect(isAllSessionsOptIn({ AGENT_HERDER_AUTOPILOT_ALL_SESSIONS: "true" })).toBe(false);
    expect(judge.decide).toHaveBeenCalledTimes(1);
  });

  it("creates a NoticePlace payload without credentials", () => {
    const payload = createNoticePlacePayload({
      title: "Autopilot human review",
      body: "Need approval",
      severity: "medium",
      dedupKey: "session-1:turn-7:human",
      correlationId: "session-1/turn-7",
    });

    expect(payload).toEqual(expect.objectContaining({
      title: "Autopilot human review",
      dedup_key: "session-1:turn-7:human",
      correlation_id: "session-1/turn-7",
      kind: "notification",
    }));
    expect(JSON.stringify(payload)).not.toContain("token");
  });

  it("scrubs bearer, API-key, password, and private-key secrets before the judge", async () => {
    const tempDir = await mkdtemp(join(tmpdir(), "agent-herder-autopilot-"));
    const transcriptPath = join(tempDir, "transcript.jsonl");
    const secrets = {
      bearer: "bearer-secret-123",
      apiKey: "api-secret-456",
      standaloneApiKey: "sk-proj-secret-012345",
      password: "password-secret-789",
      privateKey: "private-key-secret-ABC",
    };
    await writeFile(
      transcriptPath,
      [
        `Authorization: Bearer ${secrets.bearer}`,
        `api_key=${secrets.apiKey}`,
        `raw_key=${secrets.standaloneApiKey}`,
        `password: ${secrets.password}`,
        "-----BEGIN PRIVATE KEY-----",
        secrets.privateKey,
        "-----END PRIVATE KEY-----",
      ].join("\n"),
      "utf8",
    );

    const lastAssistantMessage = [
      `Bearer ${secrets.bearer}-last`,
      `apiKey: ${secrets.apiKey}-last`,
      `password=${secrets.password}-last`,
    ].join(" ");
    const judge = {
      decide: vi.fn(async () => ({
        kind: "done",
        summary: "finished",
        notify: false,
      } satisfies AutopilotDecision)),
    };
    const core = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    try {
      await expect(
        core.handleStop({ ...baseInput, transcript_path: transcriptPath, last_assistant_message: lastAssistantMessage }),
      ).resolves.toEqual({});

      const judgeInput = judge.decide.mock.calls[0]?.[0];
      expect(judgeInput).toBeDefined();
      const serialized = JSON.stringify(judgeInput);
      for (const secret of Object.values(secrets)) {
        expect(serialized).not.toContain(secret);
      }
      expect(judgeInput?.evidence).toContain("[REDACTED_BEARER]");
      expect(judgeInput?.evidence).toContain("[REDACTED_API_KEY]");
      expect(judgeInput?.evidence).toContain("[REDACTED_PASSWORD]");
      expect(judgeInput?.evidence).toContain("[REDACTED_PRIVATE_KEY]");
      expect(judgeInput?.hook.last_assistant_message).toContain("[REDACTED_BEARER]");
    } finally {
      await rm(tempDir, { recursive: true, force: true });
    }
  });

  it("keeps a long transcript from evicting the last assistant message", async () => {
    const tempDir = await mkdtemp(join(tmpdir(), "agent-herder-autopilot-"));
    const transcriptPath = join(tempDir, "transcript.txt");
    const lastAssistantMessage = "Последнее сообщение ассистента ✅";
    await writeFile(transcriptPath, "transcript line\n".repeat(4_000), "utf8");

    try {
      const evidence = await readBoundedEvidence(transcriptPath, lastAssistantMessage);
      expect(Buffer.byteLength(evidence, "utf8")).toBeLessThanOrEqual(16 * 1024);
      expect(evidence).toContain(`Last assistant message:\n${lastAssistantMessage}`);
    } finally {
      await rm(tempDir, { recursive: true, force: true });
    }
  });

  it("enforces the evidence budget in UTF-8 bytes", async () => {
    const evidence = await readBoundedEvidence(null, "😀".repeat(10_000));
    expect(Buffer.byteLength(evidence, "utf8")).toBeLessThanOrEqual(16 * 1024);
    expect(evidence).toContain("Last assistant message:");
  });

  it("retries a live state lock, then fails closed after a bounded wait", async () => {
    const tempDir = await mkdtemp(join(tmpdir(), "agent-herder-autopilot-"));
    const lockPath = join(tempDir, "state.lock");

    try {
      await writeFile(lockPath, "held", "utf8");
      const releaseHeldLock = setTimeout(() => {
        void unlink(lockPath);
      }, 30);
      const started = Date.now();
      const release = await acquireLock(lockPath, { waitMs: 250, retryIntervalMs: 10 });
      clearTimeout(releaseHeldLock);
      expect(release).not.toBeNull();
      expect(Date.now() - started).toBeGreaterThanOrEqual(20);
      await release?.();

      await writeFile(lockPath, "live", "utf8");
      const boundedStart = Date.now();
      await expect(
        acquireLock(lockPath, { waitMs: 50, retryIntervalMs: 10 }),
      ).resolves.toBeNull();
      expect(Date.now() - boundedStart).toBeGreaterThanOrEqual(40);

      await writeFile(lockPath, "999999\n", "utf8");
      const staleAt = new Date(Date.now() - 121_000);
      await utimes(lockPath, staleAt, staleAt);
      const staleRelease = await acquireLock(lockPath, { waitMs: 50, retryIntervalMs: 10 });
      expect(staleRelease).not.toBeNull();
      await staleRelease?.();

      await writeFile(lockPath, `${process.pid}\n`, "utf8");
      await expect(forceUnlock(lockPath)).resolves.toBe(false);
      await writeFile(lockPath, "999999\n", "utf8");
      await expect(forceUnlock(lockPath)).resolves.toBe(true);
    } finally {
      await rm(tempDir, { recursive: true, force: true });
    }
  });

  it("lets a first Stop event with nullable transcript fields reach the judge", async () => {
    const judge = { decide: vi.fn(async () => ({ kind: "done", summary: "finished", notify: false } satisfies AutopilotDecision)) };
    const core = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    expect(judge.decide).toHaveBeenCalledTimes(1);
  });

  it("does not continue after a done decision", async () => {
    const core = createAutopilotCore({
      judge: { decide: vi.fn(async () => ({ kind: "done", summary: "finished", notify: true } satisfies AutopilotDecision)) },
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
  });

  it("records a quiet completion without notifying or re-judging it", async () => {
    const sink = { send: vi.fn(async () => undefined) };
    const judge = { decide: vi.fn(async () => ({ kind: "done", summary: "finished", notify: false } satisfies AutopilotDecision)) };
    const receipts = new Map();
    const onDecision = vi.fn();
    const core = createAutopilotCore({
      judge,
      notify: sink,
      allowSessions: new Set(["session-1"]),
      receiptStore: receipts,
      onDecision,
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    expect(sink.send).not.toHaveBeenCalled();
    expect(judge.decide).toHaveBeenCalledTimes(1);
    expect(onDecision).toHaveBeenCalledWith({ kind: "done", summary: "finished", notify: false });
    expect([...receipts.values()]).toEqual([{ kind: "done" }]);
  });

  it("keeps a failed completion notice durable and retries it without re-judging", async () => {
    const judge = { decide: vi.fn(async () => ({ kind: "done", summary: "finished", notify: true } satisfies AutopilotDecision)) };
    const sink = { send: vi.fn(async () => {
      if (sink.send.mock.calls.length === 1) throw new Error("Notice Place unavailable");
    }) };
    const receipts = new Map();
    const core = createAutopilotCore({
      judge,
      notify: sink,
      allowSessions: new Set(["session-1"]),
      receiptStore: receipts,
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    expect(judge.decide).toHaveBeenCalledTimes(1);
    expect([...receipts.values()]).toEqual([expect.objectContaining({
      kind: "done",
      pendingNotice: expect.objectContaining({ dedup_key: "agent-herder:done:session-1:turn-7" }),
    })]);

    await expect(core.handleStop(baseInput)).resolves.toEqual({});
    expect(judge.decide).toHaveBeenCalledTimes(1);
    expect(sink.send).toHaveBeenCalledTimes(2);
    expect([...receipts.values()]).toEqual([{ kind: "done" }]);
  });

  it("persists the pending completion notice outbox across hook processes", async () => {
    const root = await mkdtemp(join(tmpdir(), "agent-herder-autopilot-receipt-"));
    const path = join(root, "receipts.json");
    const pendingNotice = createNoticePlacePayload({
      title: "Agent Herder завершил работу",
      body: "finished",
      severity: "low",
      dedupKey: "agent-herder:done:session-1:turn-7",
      correlationId: "session-1/turn-7",
      project: "agent-herder",
      recipient: "me",
      kind: "notification",
    });
    await persistReceiptStore(path, new Map([["receipt", { kind: "done", pendingNotice }]]));

    await expect(loadReceiptStore(path)).resolves.toEqual(new Map([["receipt", { kind: "done", pendingNotice }]]));
    await rm(root, { recursive: true, force: true });
  });

  it("drains persisted completion notices independently of a new Stop event", async () => {
    const sink = { send: vi.fn(async () => undefined) };
    const pendingNotice = createNoticePlacePayload({
      title: "Agent Herder завершил работу",
      body: "finished",
      severity: "low",
      dedupKey: "agent-herder:done:session-1:turn-7",
      correlationId: "session-1/turn-7",
      project: "agent-herder",
      recipient: "me",
      kind: "notification",
    });
    const receipts = new Map([["receipt", { kind: "done" as const, pendingNotice }]]);

    await expect(drainPendingNotices(receipts, sink)).resolves.toBe(1);
    expect(sink.send).toHaveBeenCalledWith(pendingNotice);
    expect(receipts).toEqual(new Map([["receipt", { kind: "done" }]]));
  });

  it("counts persisted continue receipts toward the session budget", async () => {
    const judge = { decide: vi.fn(async () => ({ kind: "continue", nextGoal: "should not run" } satisfies AutopilotDecision)) };
    const sink = { send: vi.fn(async () => undefined) };
    const core = createAutopilotCore({
      judge,
      notify: sink,
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map([
        ["session-1:previous-turn", { kind: "continue" }],
        ["session-1:turn-after-budget:iteration-1", { kind: "continue" }],
      ]),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop({ ...baseInput, turn_id: "turn-after-budget" })).resolves.toEqual({});
    expect(judge.decide).toHaveBeenCalledTimes(1);
    expect(sink.send).toHaveBeenCalledTimes(1);
  });

  it("still lets the judge declare done after the continuation budget is spent", async () => {
    const decisions: AutopilotDecision[] = [
      { kind: "continue", nextGoal: "Run the focused verification" },
      { kind: "done", summary: "Verification passed", notify: false },
    ];
    const judge = { decide: vi.fn(async () => decisions.shift()!) };
    const core = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({ decision: "block", reason: "Run the focused verification" });
    await expect(core.handleStop({ ...baseInput, stop_hook_active: true, last_assistant_message: "Verification passed." })).resolves.toEqual({});
    expect(judge.decide).toHaveBeenCalledTimes(2);
  });

  it("does not reset the continuation budget for a new native turn", async () => {
    const judge = { decide: vi.fn(async () => ({ kind: "continue", nextGoal: "Continue the current user turn" } satisfies AutopilotDecision)) };
    const core = createAutopilotCore({
      judge,
      notify: { send: vi.fn(async () => undefined) },
      allowSessions: new Set(["session-1"]),
      receiptStore: new Map(),
      maxContinuationsPerSession: 1,
    });

    await expect(core.handleStop(baseInput)).resolves.toEqual({ decision: "block", reason: "Continue the current user turn" });
    await expect(core.handleStop({ ...baseInput, turn_id: "turn-8", last_assistant_message: "A new user turn is incomplete." })).resolves.toEqual({});
    expect(judge.decide).toHaveBeenCalledTimes(2);
  });

  it("parses an OpenAI-compatible judge response without exposing credentials", async () => {
    const fetchImpl = vi.fn<typeof fetch>(async (_url, init) => {
      const request = JSON.parse(String(init?.body));
      expect(request.messages[0].content).toContain("proceed, modify, or abort");
      expect(request.messages[0].content).toContain("remaining_continuations is 0");
      expect(request.messages[1].content).toContain("session-1");
      expect(request.messages[1].content).toContain("bounded evidence");
      expect(request.stream).toBe(false);
      return new Response(
        JSON.stringify({
          choices: [{ message: { content: JSON.stringify({ kind: "done", summary: "finished", notify: false }) } }],
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    });
    const judge = createOpenAICompatibleJudge({
      baseUrl: "https://judge.example/v1",
      model: "test-model",
      token: "judge-secret",
      fetchImpl,
    });

    await expect(judge.decide({ hook: baseInput, evidence: "bounded evidence", remainingContinuations: 1 })).resolves.toEqual({
      kind: "done",
      summary: "finished",
      notify: false,
    });
    expect(fetchImpl).toHaveBeenCalledWith(
      "https://judge.example/v1/chat/completions",
      expect.objectContaining({
        method: "POST",
        headers: expect.objectContaining({ authorization: "Bearer judge-secret" }),
      }),
    );
  });

  it("accepts a fenced JSON decision from an OpenAI-compatible judge", async () => {
    const fetchImpl = vi.fn<typeof fetch>(async () =>
      new Response(
        JSON.stringify({
          choices: [{ message: { content: '```json\n{"kind":"continue","nextGoal":"Продолжить проверку"}\n```' } }],
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      ),
    );
    const judge = createOpenAICompatibleJudge({
      baseUrl: "https://judge.example/v1",
      model: "test-model",
      fetchImpl,
    });

    await expect(judge.decide({ hook: baseInput, evidence: "", remainingContinuations: 1 })).resolves.toEqual({
      kind: "continue",
      nextGoal: "Продолжить проверку",
    });
  });

  it("sends only the NoticePlace event contract through the notification sink", async () => {
    const fetchImpl = vi.fn<typeof fetch>(async (_url, init) => {
      expect(init?.headers).toEqual(expect.objectContaining({
        authorization: "Bearer notify-secret",
        "idempotency-key": "request-7",
      }));
      const payload = JSON.parse(String(init?.body));
      expect(payload.schema).toBe("notify.event.v1");
      expect(payload).toMatchObject({
        kind: "incident",
        event_type: "health.degraded",
        source_id: "agent-herder-autostart",
        host_id: "server-100",
        signal_type: "unfinished-session-autostart-failed",
      });
      expect(payload).not.toHaveProperty("token");
      return new Response(null, { status: 202 });
    });
    const sink = createNoticePlaceSink({
      eventUrl: "https://notify.example/v1/events",
      token: "notify-secret",
      fetchImpl,
    });

    await sink.send(createNoticePlacePayload({
      title: "Needs review",
      body: "Please decide",
      severity: "medium",
      dedupKey: "agent-herder:human:session-1:turn-7",
      correlationId: "session-1/turn-7",
      idempotencyKey: "request-7",
      kind: "incident",
      eventType: "health.degraded",
      sourceId: "agent-herder-autostart",
      hostId: "server-100",
      signalType: "unfinished-session-autostart-failed",
    }));
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
});
