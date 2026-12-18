import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SessionSupervisor } from "../src/session-supervisor.js";
import type { HarnessAdapter } from "../src/types/index.js";

const roots: string[] = [];
afterEach(async () => {
  vi.restoreAllMocks();
  await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true })));
});

async function fixture() {
  const root = await mkdtemp(join(tmpdir(), "herder-process-dispatch-"));
  roots.push(root);
  const session = { id: "session", harness: "codex", cwd: root, title: "isolated",
    status: "idle", needsPermission: false, lastActivity: new Date().toISOString(), meta: { nativeStateObserved: true } };
  const adapter = { type: "codex", name: "fixture", getSession: vi.fn(async () => session),
    sendMessage: vi.fn(async () => ({ ok: true, admitted: true })) } as unknown as HarnessAdapter;
  const adapters = new Map([["codex", adapter]]);
  const held = { value: false };
  const processWaits = { blocks: vi.fn(async () => held.value) };
  return { root, session, adapter, adapters, held, processWaits };
}

describe("process wait fences at native admission", () => {
  it("blocks native automatic sends while allowing an explicit human message", async () => {
    const f = await fixture();
    const humanStops = { isHeld: vi.fn(async () => false), observe: vi.fn(async () => false) };
    const supervisor = new SessionSupervisor(f.adapters, { convert: vi.fn() } as never, undefined, {
      processWaits: f.processWaits, humanStopStore: humanStops as never, autoResumeFailedSessions: false,
    });
    vi.spyOn(supervisor as any, "releaseHumanStop").mockResolvedValue(undefined);
    vi.spyOn(supervisor as any, "publishSessionChanged").mockImplementation(() => {});
    f.held.value = true;
    expect(await supervisor.sendMessage("codex", "session", { origin: "automation", message: "automatic" }))
      .toMatchObject({ ok: false, notSubmitted: true, error: "process_wait_active" });
    expect(f.adapter.sendMessage).not.toHaveBeenCalled();
    expect(f.adapter.getSession).not.toHaveBeenCalled();
    f.processWaits.blocks.mockClear();
    expect(await supervisor.sendMessage("codex", "session", { origin: "human", message: "human" }))
      .toMatchObject({ ok: true });
    expect(f.adapter.sendMessage).toHaveBeenCalledTimes(1);
    expect(f.processWaits.blocks).not.toHaveBeenCalled();
  });

  it("rechecks the wait after an asynchronous fleet admission callback", async () => {
    const f = await fixture();
    const admissionGate = vi.fn(async () => { f.held.value = true; return { allowed: true as const }; });
    const supervisor = new SessionSupervisor(f.adapters, { convert: vi.fn() } as never, undefined, {
      processWaits: f.processWaits, admissionGate, autoResumeFailedSessions: false,
    });
    expect(await supervisor.sendMessage("codex", "session", { origin: "automation", message: "automatic" }))
      .toMatchObject({ ok: false, notSubmitted: true, error: "process_wait_active" });
    expect(admissionGate).toHaveBeenCalledTimes(1);
    expect(f.adapter.sendMessage).not.toHaveBeenCalled();
    expect(f.adapter.getSession).not.toHaveBeenCalled();
  });
});
