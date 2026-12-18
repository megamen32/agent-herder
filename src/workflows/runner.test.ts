import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { WorkflowRunner } from "./runner.js";
import { WorkflowStore } from "./store.js";

describe("durable workflows", () => {
  it("refuses a Rust workflow envelope without touching it", async () => {
    const root = await mkdtemp(join(tmpdir(), "herder-workflow-"));
    try {
      const path = join(root, "workflows.json");
      const envelope = JSON.stringify({ workflows: null, herder_workflows_v2: { revisions: [], state: [], automations: [{ enabled: false }] } });
      await writeFile(path, envelope);
      await expect(new WorkflowStore(root).saveWorkflow("demo", "export async function main() {}")).rejects.toThrow("Incompatible workflow store");
      expect(await readFile(path, "utf8")).toBe(envelope);
    } finally { await rm(root, { recursive: true, force: true }); }
  });
  it("type-checks and replays journaled calls after a wait", async () => {
    const root = await mkdtemp(join(tmpdir(), "herder-workflow-"));
    try {
      const store = new WorkflowStore(root);
      await store.saveWorkflow("demo", "export async function main(args: unknown, workflow: any) { await workflow.agent('codex').ask('hello'); await workflow.sleep(60_000); }");
      const dispatched: { name: string; key: string }[] = [];
      const host = {
        call: async () => { throw new Error("unexpected immediate call"); },
        dispatch: async (name: string, _args: unknown[], _runId: string, key: string) => {
          dispatched.push({ name, key });
        },
      };
      const first = await new WorkflowRunner(store, host).start("demo", {});
      expect(first.status).toBe("waiting");
      expect(dispatched.map(call => call.name)).toEqual(["agent.ask"]);
      const runner = new WorkflowRunner(store, host);
      const second = await runner.completeCall(first.id, dispatched[0].key, { ok: true, value: "ok" });
      expect(second.status).toBe("waiting");
      expect(dispatched.map(call => call.name)).toEqual(["agent.ask", "sleep"]);
      const completed = await runner.completeCall(first.id, dispatched[1].key, { ok: true, value: null });
      expect(completed.status).toBe("completed");
      expect(dispatched.map(call => call.name)).toEqual(["agent.ask", "sleep"]);
    } finally { await rm(root, { recursive: true, force: true }); }
  });
  it("rejects type errors before saving", async () => {
    const root = await mkdtemp(join(tmpdir(), "herder-workflow-"));
    try { await expect(new WorkflowStore(root).saveWorkflow("bad", "export async function main() { const n: number = 'wrong'; }")).rejects.toThrow(); }
    finally { await rm(root, { recursive: true, force: true }); }
  });
});
