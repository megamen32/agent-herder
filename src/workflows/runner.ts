import { createHash } from "node:crypto";
import vm from "node:vm";
import ts from "typescript";
import { WorkflowStore, type WorkflowRun } from "./store.js";

export class WorkflowSuspended extends Error { constructor(readonly call: string) { super("workflow suspended"); } }
export type WorkflowHost = { call(name: string, args: unknown[]): Promise<unknown> };

export class WorkflowRunner {
  constructor(private readonly store: WorkflowStore, private readonly host: WorkflowHost) {}
  async start(workflow: string, args: unknown): Promise<WorkflowRun> {
    const id = "run_" + createHash("sha256").update(JSON.stringify([workflow, args, Date.now()])).digest("hex").slice(0, 20);
    const run: WorkflowRun = { id, workflow, args, status: "running", nextCall: 0, journal: {} }; await this.store.saveRun(run); return this.execute(run);
  }
  async resume(id: string) { const run = await this.store.run(id); if (!run) throw new Error("workflow run not found"); return this.execute(run); }
  private async execute(run: WorkflowRun): Promise<WorkflowRun> {
    const record = await this.store.get(run.workflow); if (!record) throw new Error("workflow not found");
    run.nextCall = 0;
    const call = async (name: string, args: unknown[]) => {
      const key = `${run.nextCall++}:${name}`;
      if (key in run.journal) return run.journal[key];
      const value = await this.host.call(name, args); run.journal[key] = value; await this.store.saveRun(run); return value;
    };
    const facade = { now: () => 0, log: (...args: unknown[]) => void args, phase: (_name: string) => undefined,
      sleep: async (ms: number) => { const key = `${run.nextCall}:sleep`; const replay = key in run.journal; await call("sleep", [ms]); if (!replay) throw new WorkflowSuspended("sleep"); },
      wait: async (condition: unknown) => { const key = `${run.nextCall}:wait`; const replay = key in run.journal; await call("wait", [condition]); if (!replay) throw new WorkflowSuspended("wait"); },
      agent: (harness: string, model?: string) => ({ ask: <T>(prompt: string) => call("agent.ask", [harness, model, prompt]) as Promise<T> }),
      deliver: (...args: unknown[]) => call("deliver", args), mcp: (...args: unknown[]) => call("mcp", args), callback: (...args: unknown[]) => call("callback", args) };
    try {
      const context = vm.createContext({ workflow: facade, args: run.args, Date: undefined, Math: undefined, fetch: undefined, process: undefined, setTimeout: undefined, clearTimeout: undefined });
      const javascript = ts.transpileModule(record.source.replace(/\bexport\s+(?=(async\s+)?function\s+main\b)/g, ""), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None } }).outputText;
      const module = new vm.Script(`(async()=>{${javascript}\nif(typeof main!=="function") throw new Error("workflow must define main(args, workflow)"); return await main(args, workflow);})()`);
      await module.runInContext(context); run.status = "completed";
    } catch (error) { if (error instanceof WorkflowSuspended) run.status = "waiting"; else { run.status = "failed"; run.error = error instanceof Error ? error.message : String(error); } }
    await this.store.saveRun(run); return run;
  }
}
