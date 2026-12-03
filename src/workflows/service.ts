import type { HarnessAdapter, HarnessEvent } from "../types/index.js";
import type { SessionSupervisor } from "../session-supervisor.js";
import { WorkflowRunner } from "./runner.js";
import { WorkflowStore, type WorkflowRun } from "./store.js";

type ServiceOptions = { store?: WorkflowStore; adapters: Map<string, HarnessAdapter>; supervisor: Pick<SessionSupervisor, "sendMessage">; tickMs?: number };

export class WorkflowService {
  readonly store: WorkflowStore;
  readonly runner: WorkflowRunner;
  private timer?: NodeJS.Timeout;
  private readonly unsubs: Array<() => void> = [];
  constructor(private readonly options: ServiceOptions) {
    this.store = options.store ?? new WorkflowStore();
    this.runner = new WorkflowRunner(this.store, { call: async () => { throw new Error("workflow host call requires dispatch"); }, dispatch: (kind, args, runId, key) => this.dispatch(kind, args, runId, key) });
  }
  async start(): Promise<() => void> {
    this.timer = setInterval(() => void this.tick(), this.options.tickMs ?? 1000);
    for (const adapter of this.options.adapters.values()) if (adapter.subscribeEvents) this.unsubs.push(adapter.subscribeEvents(event => void this.observe(event)));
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
        else if (pending.kind === "agent.ask" && pending.dispatched !== true) await this.dispatch(pending.kind, [pending.args], run.id, key);
      }
      if (run.status === "waiting" && Object.values(run.pending ?? {}).every(p => p.dispatched === true || p.kind === "sleep")) await this.runner.resume(run.id).catch(() => undefined);
    }
  }
  private async dispatch(kind: string, args: unknown[], runId: string, key: string): Promise<void> {
    const run = await this.store.run(runId); if (!run?.pending?.[key] || run.pending[key].dispatched) return;
    const pending = run.pending[key]; pending.dispatched = true; if (kind === "sleep") { const value = pending.args as { ms?: number }; pending.dueAt = new Date(Date.now() + Number(value?.ms ?? 0)).toISOString(); await this.store.saveRun(run); return; }
    if (kind !== "agent.ask") { await this.store.saveRun(run); return; }
    const request = (args[0] ?? {}) as { harness?: string; model?: string; prompt?: string; session?: string };
    const harness = request.harness ?? "codex"; const adapter = this.options.adapters.get(harness); if (!adapter) throw new Error(`Unknown workflow harness '${harness}'`);
    const sessionId = request.session ?? (await adapter.createSession?.({ name: `wf_${runId}_${key.replace(/:/g, "_")}`, cwd: process.cwd(), model: request.model } as never))?.id;
    if (!sessionId) throw new Error("workflow agent.ask requires a session or a harness with createSession");
    pending.sessionId = sessionId; await this.store.saveRun(run);
    await this.options.supervisor.sendMessage(harness, sessionId, { message: request.prompt ?? "", inputId: `${runId}+${key}`, origin: "automation", queue: true });
  }
  private async observe(event: HarnessEvent): Promise<void> {
    if (event.kind !== "turn.completed" || !event.sessionId) return;
    for (const run of await this.store.runs()) for (const [key, pending] of Object.entries(run.pending ?? {})) if (pending.kind === "agent.ask" && pending.sessionId === event.sessionId) {
      const adapter = this.options.adapters.get(event.harness); const messages = await adapter?.getSessionMessages?.(event.sessionId, 20); const last = messages?.slice().reverse().find(message => message.role === "assistant")?.text ?? event.data?.text ?? "";
      const text = typeof last === "string" ? last : String(last); let value: unknown = text; try { value = JSON.parse(text); } catch { /* plain assistant text */ }
      await this.runner.completeCall(run.id, key, { ok: true, value });
    }
  }
}
