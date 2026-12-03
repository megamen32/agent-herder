import { createHash } from "node:crypto";
import { compileWorkflow, runWorkflowStep, type Journal, type PendingCall } from "./engine.js";
import { WorkflowStore, type WorkflowRun } from "./store.js";

export type WorkflowHost = { call(name: string, args: unknown[]): Promise<unknown>; dispatch?(name: string, args: unknown[], runId: string, key: string): Promise<void> };
const durableKinds = new Set(["agent.ask", "sleep", "wait"]);

export class WorkflowRunner {
  constructor(private readonly store: WorkflowStore, private readonly host: WorkflowHost) {}
  async start(workflow: string, args: unknown): Promise<WorkflowRun> { const id = "run_" + createHash("sha256").update(JSON.stringify([workflow, args, Date.now()])).digest("hex").slice(0, 20); const run: WorkflowRun = { id, workflow, args, status: "running", nextCall: 0, journal: {}, pending: {} }; await this.store.saveRun(run); return this.step(run); }
  async resume(id: string) { const run = await this.store.run(id); if (!run) throw new Error("workflow run not found"); return this.step(run); }
  private async step(run: WorkflowRun): Promise<WorkflowRun> {
    const record = await this.store.get(run.workflow); if (!record) throw new Error("workflow not found"); const blocks = await this.store.blocks(); const compiled = compileWorkflow(blocks.map(block => block.source).join("\n") + "\n" + record.source); const journal = run.journal as Journal;
    for (;;) { const result = await runWorkflowStep(compiled, run.args, journal); if (result.status === "completed") { run.status = "completed"; delete run.pending; await this.store.saveRun(run); return run; } if (result.status === "failed") { run.status = "failed"; run.error = result.error; await this.store.saveRun(run); return run; } run.status = "waiting"; const prior = run.pending ?? {}; run.pending = Object.fromEntries(result.pending.map(call => [call.key, { ...prior[call.key], kind: call.kind, args: call.args }])); await this.store.saveRun(run); for (const call of result.pending.filter(item => durableKinds.has(item.kind))) { if (this.host.dispatch) void this.host.dispatch(call.kind, [call.args], run.id, call.key); else void this.startDurable(run, call).catch(() => undefined); } const immediate = result.pending.filter(call => !durableKinds.has(call.kind)); if (!immediate.length) return run; for (const call of immediate) await this.complete(run, call); run.status = "running"; }
  }
  private async startDurable(run: WorkflowRun, call: PendingCall): Promise<void> { try { const value = await this.host.call(call.kind, [call.args]); await this.completeCall(run.id, call.key, { ok: true, value }); } catch (error) { await this.completeCall(run.id, call.key, { ok: false, error: error instanceof Error ? error.message : String(error) }); } }
  private async complete(run: WorkflowRun, call: PendingCall): Promise<void> { try { run.journal[call.key] = { ok: true, value: await this.host.call(call.kind, [call.args]) }; } catch (error) { run.journal[call.key] = { ok: false, error: error instanceof Error ? error.message : String(error) }; } delete run.pending?.[call.key]; await this.store.saveRun(run); }
  async completeCall(runId: string, key: string, result: { ok: true; value: unknown } | { ok: false; error: string }): Promise<WorkflowRun> { const run = await this.store.run(runId); if (!run) throw new Error("workflow run not found"); run.journal[key] = result; delete run.pending?.[key]; await this.store.saveRun(run); return this.step(run); }
}
