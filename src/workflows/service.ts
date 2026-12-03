import type { HarnessAdapter, HarnessEvent } from "../types/index.js";
import type { SessionSupervisor } from "../session-supervisor.js";
import { WorkflowRunner } from "./runner.js";
import { WorkflowStore, type WorkflowRun } from "./store.js";
import { handleNewOrResume } from "../mcp-tools/handlers.js";

type ServiceOptions = { store?: WorkflowStore; adapters: Map<string, HarnessAdapter>; supervisor: Pick<SessionSupervisor, "sendMessage">; tickMs?: number };

export class WorkflowService {
  readonly store: WorkflowStore;
  readonly runner: WorkflowRunner;
  private timer?: NodeJS.Timeout;
  private readonly unsubs: Array<() => void> = [];
  constructor(private readonly options: ServiceOptions) {
    this.store = options.store ?? new WorkflowStore();
    this.runner = new WorkflowRunner(this.store, { call: async () => { throw new Error("workflow host call requires dispatch"); }, dispatch: (kind, args, runId, key) => this.attemptDispatch(runId, key, kind, args) });
  }
  async start(): Promise<() => void> {
    this.timer = setInterval(() => { void this.tick().catch(error => console.error("[workflow] tick failed", error)); }, this.options.tickMs ?? 1000);
    for (const adapter of this.options.adapters.values()) if (adapter.subscribeEvents) this.unsubs.push(adapter.subscribeEvents(event => { void this.observe(event).catch(error => console.error("[workflow] event failed", error)); }));
    await this.tick();
    return () => this.stop();
  }
  stop(): void { if (this.timer) clearInterval(this.timer); this.timer = undefined; for (const unsubscribe of this.unsubs.splice(0)) unsubscribe(); }
  async run(name: string, args: unknown) { return this.runner.start(name, args); }
  private async tick(): Promise<void> {
    const now = Date.now();
    for (const run of await this.store.runs()) {
      if (run.status !== "waiting") continue;
      for (const [key, pending] of Object.entries(run.pending ?? {})) {
        if (pending.kind === "sleep" && pending.dueAt && Date.parse(pending.dueAt) <= now) await this.runner.completeCall(run.id, key, { ok: true, value: true });
        else if (pending.kind === "agent.ask" && pending.dispatched !== true) await this.attemptDispatch(run.id, key, pending.kind, [pending.args]);
      }
      if (run.status === "waiting" && Object.values(run.pending ?? {}).every(p => p.dispatched === true || p.kind === "sleep")) await this.runner.resume(run.id).catch(() => undefined);
    }
  }
  private async attemptDispatch(runId: string, key: string, kind: string, args: unknown[]): Promise<void> {
    try { await this.dispatch(kind, args, runId, key); }
    catch (error) {
      const run = await this.store.run(runId); const pending = run?.pending?.[key]; if (!run || !pending) return;
      pending.attempts = (pending.attempts ?? 0) + 1; pending.lastError = error instanceof Error ? error.message : String(error); await this.store.saveRun(run);
      console.error(`[workflow] dispatch failed runId=${runId} key=${key} attempt=${pending.attempts}: ${pending.lastError}`);
      if (pending.attempts >= 5) await this.runner.completeCall(runId, key, { ok: false, error: pending.lastError });
    }
  }
  private async dispatch(kind: string, args: unknown[], runId: string, key: string): Promise<void> {
    const run = await this.store.run(runId); if (!run?.pending?.[key] || run.pending[key].dispatched) return;
    const pending = run.pending[key]; if (kind === "sleep") { const value = pending.args as { ms?: number }; pending.dueAt = pending.dueAt ?? new Date(Date.now() + Number(value?.ms ?? 0)).toISOString(); pending.dispatched = true; await this.store.saveRun(run); return; }
    if (kind !== "agent.ask") { await this.store.saveRun(run); return; }
    const request = (args[0] ?? {}) as { harness?: string; model?: string; prompt?: string; session?: string; cwd?: string };
    const harness = request.harness ?? "codex"; const adapter = this.options.adapters.get(harness); if (!adapter) throw new Error(`Unknown workflow harness '${harness}'`);
    let sessionId = request.session;
    const result = JSON.parse(await handleNewOrResume(this.options.adapters, { harness, ...(sessionId ? { sessionId } : { name: `wf_${runId}_${key.replace(/:/g, "_")}`, cwd: request.cwd ?? process.env.AGENT_HERDER_WORKFLOW_STATE ?? process.cwd() }), message: request.prompt ?? "", ...(request.model ? { model: request.model } : {}), inputId: `${runId}+${key}`, humanRequested: false, mode: "queue" }));
    if (result.ok === false) throw new Error(String(result.reason ?? result.error ?? "workflow delivery failed"));
    sessionId = String(result.sessionId ?? sessionId ?? ""); if (!sessionId) throw new Error("workflow delivery did not return a sessionId");
    const latest = await this.store.run(runId); if (latest?.pending?.[key]) { latest.pending[key].sessionId = sessionId; latest.pending[key].dispatched = true; await this.store.saveRun(latest); }
  }
  private async observe(event: HarnessEvent): Promise<void> {
    if ((event.kind !== "turn.completed" && event.kind !== "turn.failed") || !event.sessionId) return;
    for (const run of await this.store.runs()) for (const [key, pending] of Object.entries(run.pending ?? {})) if (pending.kind === "agent.ask" && pending.sessionId === event.sessionId) {
      if (event.kind === "turn.failed") { await this.runner.completeCall(run.id, key, { ok: false, error: String(event.data?.error ?? "native turn failed") }); continue; }
      const adapter = this.options.adapters.get(event.harness); const messages = await adapter?.getSessionMessages?.(event.sessionId, 20); const last = messages?.slice().reverse().find(message => message.role === "assistant")?.text ?? event.data?.text ?? "";
      const text = typeof last === "string" ? last : String(last); let value: unknown = text; try { value = JSON.parse(text); } catch { /* plain assistant text */ }
      await this.runner.completeCall(run.id, key, { ok: true, value });
    }
  }
}
