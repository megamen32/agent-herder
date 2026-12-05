import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { WorkflowRunner } from "./runner.js";
import { WorkflowStore } from "./store.js";

describe("durable workflows", () => {
  it("type-checks and replays journaled calls after a wait", async () => {
    const root = await mkdtemp(join(tmpdir(), "herder-workflow-"));
    try {
      const store = new WorkflowStore(root);
      await store.saveWorkflow("demo", "export async function main(args: unknown, workflow: any) { await workflow.agent('codex').ask('hello'); await workflow.sleep(60_000); }");
      let asks = 0;
      const host = { call: async (name: string) => { if (name === "agent.ask") asks++; return "ok"; } };
      const first = await new WorkflowRunner(store, host).start("demo", {});
      expect(first.status).toBe("waiting"); expect(asks).toBe(1);
      await new Promise(resolve => setTimeout(resolve, 10));
      const second = await new WorkflowRunner(store, host).resume(first.id);
      expect(second.status).toBe("completed"); expect(asks).toBe(1);
    } finally { await rm(root, { recursive: true, force: true }); }
  });
  it("rejects type errors before saving", async () => {
    const root = await mkdtemp(join(tmpdir(), "herder-workflow-"));
    try { await expect(new WorkflowStore(root).saveWorkflow("bad", "export async function main() { const n: number = 'wrong'; }")).rejects.toThrow(); }
    finally { await rm(root, { recursive: true, force: true }); }
  });
});
