import type { McpServer } from "@modelcontextprotocol/server";
import { z } from "zod";
import { WorkflowRunner } from "../workflows/runner.js";
import { WorkflowStore } from "../workflows/store.js";
import type { WorkflowRun } from "../workflows/store.js";
import { structuredResult } from "./results.js";

export function registerWorkflowTools(server: McpServer, options: { store?: WorkflowStore; runner?: WorkflowRunner; service?: { store: WorkflowStore; runner: WorkflowRunner; run(name: string, args: unknown): Promise<WorkflowRun> } } = {}): void {
  const store = options.store ?? new WorkflowStore();
  const runner = options.runner ?? options.service?.runner;
  server.registerTool("workflow", { description: "Manage durable TypeScript workflows. Save type-checks before accepting. A run replays journaled facade calls after restart. Actions are save, list, get, run, status, cancel, trigger.", inputSchema: z.object({ action: z.enum(["save", "list", "get", "run", "status", "cancel", "trigger"]), name: z.string().min(1).optional(), source: z.string().optional(), runId: z.string().optional(), args: z.unknown().optional(), event: z.unknown().optional() }) }, async input => {
    if (input.action === "save") return structuredResult(await store.saveWorkflow(input.name!, input.source!));
    if (input.action === "list") return structuredResult({ workflows: await store.list() });
    if (input.action === "get") return structuredResult({ workflow: await store.get(input.name!) });
    if (input.action === "run" || input.action === "trigger") { if (options.service) return structuredResult(await options.service.run(input.name!, input.action === "trigger" ? input.event : input.args)); if (!runner) throw new Error("workflow runner is unavailable"); return structuredResult(await runner.start(input.name!, input.action === "trigger" ? input.event : input.args)); }
    if (input.action === "status") return structuredResult({ run: await store.run(input.runId!) });
    if (input.action === "cancel") { const run = await store.run(input.runId!); if (!run) throw new Error("workflow run not found"); run.status = "cancelled"; await store.saveRun(run); return structuredResult(run); }
    throw new Error("workflow action requires a name");
  });
  server.registerTool("block", { description: "Save, list, or read reusable typed workflow blocks.", inputSchema: z.object({ action: z.enum(["save", "list", "get"]), name: z.string().optional(), signature: z.string().optional(), source: z.string().optional() }) }, async input => {
    if (input.action === "save") return structuredResult(await store.saveBlock(input.name!, input.signature!, input.source!));
    if (input.action === "get") return structuredResult({ block: await store.block(input.name!) });
    return structuredResult({ blocks: await store.blocks() });
  });
}
