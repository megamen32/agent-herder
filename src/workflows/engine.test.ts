import { describe, expect, it } from "vitest";
import { compileWorkflow, runWorkflowStep, type Journal } from "./engine.js";

const source = `
interface Fix { pr: number }
export default async function main(args: { name: string }, wf: any): Promise<string> {
  phase("ask");
  const a = await agent("codex", "gpt-6.2-sol").ask<Fix>("fix " + args.name);
  const b = await sleep(60000);
  const [c, d] = await Promise.all([mcp("hub", "x", {}), mcp("hub", "y", {})]);
  log("got", a, c, d);
  phase("done");
  return [a.pr, b, c, d].join(",");
}
`;

describe("workflow replay engine", () => {
  it("advances one step per journaled result and fans out Promise.all", async () => {
    const js = compileWorkflow(source);
    const journal: Journal = {};
    const steps: string[][] = [];
    for (let i = 0; i < 10; i++) {
      const step = await runWorkflowStep(js, { name: "x" }, journal);
      if (step.status === "completed") {
        expect(step.value).toBe("7,slept,C,D");
        expect(step.phase).toBe("done");
        expect(step.logs[0]).toContain("got");
        expect(steps).toEqual([["0:agent.ask"], ["1:sleep"], ["2:mcp", "3:mcp"]]);
        return;
      }
      if (step.status === "failed") throw new Error(step.error);
      steps.push(step.pending.map(p => p.key));
      for (const p of step.pending) {
        const value = p.kind === "agent.ask" ? { pr: 7 } : p.kind === "sleep" ? "slept" : p.key.startsWith("2") ? "C" : "D";
        journal[p.key] = { ok: true, value };
      }
    }
    throw new Error("did not complete");
  });

  it("propagates journaled failures so retry() moves to a new call", async () => {
    const js = compileWorkflow(`export default async () => retry(3, () => agent("codex").ask("go"));`);
    const journal: Journal = { "0:agent.ask": { ok: false, error: "overloaded" } };
    const step = await runWorkflowStep(js, null, journal);
    expect(step.status).toBe("suspended");
    if (step.status === "suspended") expect(step.pending.map(p => p.key)).toEqual(["1:agent.ask"]);
  });

  it("blocks nondeterminism and reports script errors", async () => {
    const js = compileWorkflow(`export default async () => Math.random();`);
    const step = await runWorkflowStep(js, null, {});
    expect(step.status).toBe("failed");
  });
});
