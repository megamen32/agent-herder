import { mkdir, readFile, writeFile, rm } from "node:fs/promises";
import { dirname, join } from "node:path";
import ts from "typescript";

export type WorkflowRecord = { name: string; source: string; updatedAt: string };
export type BlockRecord = { name: string; signature: string; source: string; updatedAt: string };
const githubWaitCi: BlockRecord = { name: "github.waitCI", signature: "(args: { repo: string; sha: string }) => Promise<unknown>", source: "var github = { waitCI: async function (args) { return await mcp('github', 'checks', args); } };", updatedAt: "builtin" };
export type WorkflowRun = { id: string; workflow: string; args: unknown; status: "running"|"waiting"|"completed"|"failed"|"cancelled"; nextCall: number; journal: Record<string, unknown>; pending?: Record<string, { kind: string; args: unknown; dispatched?: boolean; dueAt?: string; sessionId?: string; turnId?: string; attempts?: number; lastError?: string }>; error?: string };

export class WorkflowStore {
  constructor(private readonly root = process.env.AGENT_HERDER_WORKFLOW_STATE || join(process.cwd(), ".herder-workflows")) {}
  private file(name: string) { return join(this.root, name); }
  private async read<T>(name: string, fallback: T): Promise<T> { try { return JSON.parse(await readFile(this.file(name), "utf8")) as T; } catch { return fallback; } }
  private async save(name: string, value: unknown) { await mkdir(dirname(this.file(name)), { recursive: true }); await writeFile(this.file(name), JSON.stringify(value, null, 2)); }
  async list(): Promise<WorkflowRecord[]> {
    let text: string;
    try { text = await readFile(this.file("workflows.json"), "utf8"); }
    catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return [];
      throw error;
    }
    const rows: unknown = JSON.parse(text);
    if (!Array.isArray(rows)) throw new Error("Incompatible workflow store: expected legacy workflow records");
    return rows;
  }
  async get(name: string) { return (await this.list()).find(row => row.name === name); }
  async saveWorkflow(name: string, source: string): Promise<WorkflowRecord> {
    await this.list();
    const checkFile = this.file(".workflow-check.ts");
    await mkdir(dirname(checkFile), { recursive: true });
    await writeFile(checkFile, `declare const args: unknown; declare const workflow: any; declare function agent(harness: string, model?: string): { ask<T>(prompt: string, options?: unknown): Promise<T> }; declare function sleep(ms: number): Promise<unknown>; declare function wait(condition: unknown): Promise<unknown>; declare function mcp(target: string, tool: string, args: unknown): Promise<unknown>; declare function deliver(request: unknown): Promise<unknown>; declare function callback(session: string, text: string): Promise<unknown>; declare function now(): Promise<unknown>; declare function log(...args: unknown[]): void; declare function phase(name: string): void; declare function retry<T>(attempts: number, fn: (attempt: number) => Promise<T>): Promise<T>; declare function fallback<T>(...fns: Array<() => Promise<T>>): Promise<T>;\n${source}`);
    const diagnostics = ts.getPreEmitDiagnostics(ts.createProgram([checkFile], { noEmit: true, target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext, strict: true, skipLibCheck: true }));
    await rm(checkFile, { force: true });
    if (diagnostics.length) throw new Error(ts.formatDiagnosticsWithColorAndContext(diagnostics, { getCurrentDirectory: () => this.root, getCanonicalFileName: file => file, getNewLine: () => "\n" }));
    const result = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } });
    if (!result.outputText.trim()) throw new Error("Workflow source is empty");
    const row = { name, source, updatedAt: new Date().toISOString() };
    const rows = (await this.list()).filter(item => item.name !== name); rows.push(row); await this.save("workflows.json", rows); return row;
  }
  async runs() { return this.read<WorkflowRun[]>("runs.json", []); }
  async run(id: string) { return (await this.runs()).find(row => row.id === id); }
  async saveRun(run: WorkflowRun) { const rows = (await this.runs()).filter(row => row.id !== run.id); rows.push(run); await this.save("runs.json", rows); }
  async blocks() { const rows = await this.read<BlockRecord[]>("blocks.json", []); return rows.some(row => row.name === githubWaitCi.name) ? rows : [githubWaitCi, ...rows]; }
  async block(name: string) { return (await this.blocks()).find(row => row.name === name); }
  async saveBlock(name: string, signature: string, source: string): Promise<BlockRecord> {
    const checkFile = this.file(".block-check.ts"); await mkdir(dirname(checkFile), { recursive: true }); await writeFile(checkFile, `${source}\nexport const __signature: ${signature} = undefined as never;`);
    const diagnostics = ts.getPreEmitDiagnostics(ts.createProgram([checkFile], { noEmit: true, target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext, strict: true, skipLibCheck: true })); await rm(checkFile, { force: true });
    if (diagnostics.length) throw new Error(ts.formatDiagnosticsWithColorAndContext(diagnostics, { getCurrentDirectory: () => this.root, getCanonicalFileName: file => file, getNewLine: () => "\n" }));
    const row = { name, signature, source, updatedAt: new Date().toISOString() }; const rows = (await this.blocks()).filter(item => item.name !== name); rows.push(row); await this.save("blocks.json", rows); return row;
  }
}
