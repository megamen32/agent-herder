import { getQuickJS, shouldInterruptAfterDeadline } from "quickjs-emscripten";
import ts from "typescript";

/**
 * Deterministic replay engine for workflow scripts.
 *
 * A step evaluates the whole script from the start in a fresh QuickJS VM. Every facade call gets a
 * deterministic key (call sequence + kind). The host bridge is one synchronous function: a journal hit
 * returns the stored outcome, a miss records the call as pending. The guest turns that into a
 * guest-native promise (resolved, rejected, or never-settling), so no host promise handles exist.
 * After draining the job queue the script has either finished or is blocked on the pending calls,
 * which the caller performs and journals before the next step.
 */
export type JournalEntry = { ok: true; value: unknown } | { ok: false; error: string };
export type Journal = Record<string, JournalEntry>;
export type PendingCall = { key: string; kind: string; args: unknown };
export type StepResult =
  | { status: "completed"; value: unknown; logs: string[]; phase?: string }
  | { status: "failed"; error: string; logs: string[]; phase?: string }
  | { status: "suspended"; pending: PendingCall[]; logs: string[]; phase?: string };

export const WORKFLOW_PRELUDE = `"use strict";
var __seq = 0;
var __logs = [];
var __phase = undefined;
function __c(kind, a) {
  var key = (__seq++) + ":" + kind;
  var r = JSON.parse(__call(key, kind, JSON.stringify(a === undefined ? null : a)));
  if (!r.done) return new Promise(function () {});
  return r.ok ? Promise.resolve(r.value) : Promise.reject(new Error(r.error));
}
Math.random = function () { throw new Error("Math.random is not available in workflows; it breaks replay"); };
globalThis.Date = undefined;
var agent = function (harness, model) {
  return { ask: function (prompt, options) { return __c("agent.ask", { harness: harness, model: model, prompt: prompt, options: options }); } };
};
var sleep = function (ms) { return __c("sleep", { ms: ms }); };
var wait = function (condition) { return __c("wait", condition); };
var mcp = function (target, tool, args) { return __c("mcp", { target: target, tool: tool, args: args }); };
var deliver = function (request) { return __c("deliver", request); };
var callback = function (session, text) { return __c("callback", { session: session, text: text }); };
var now = function () { return __c("now", null); };
var log = function () { __logs.push(Array.prototype.map.call(arguments, function (x) { return typeof x === "string" ? x : JSON.stringify(x); }).join(" ")); };
var phase = function (name) { __phase = String(name); };
var retry = async function (attempts, fn) {
  var last;
  for (var i = 0; i < attempts; i++) { try { return await fn(i); } catch (e) { last = e; } }
  throw last;
};
var fallback = async function () {
  var last;
  for (var i = 0; i < arguments.length; i++) { try { return await arguments[i](); } catch (e) { last = e; } }
  throw last;
};
var workflow = { agent: agent, sleep: sleep, wait: wait, mcp: mcp, deliver: deliver, callback: callback, now: now, log: log, phase: phase, retry: retry, fallback: fallback };
var exports = {};
var module = { exports: exports };
`;

/** TypeScript → plain script (CommonJS-shaped so `export` works without module mode). */
export function compileWorkflow(source: string): string {
  return ts.transpileModule(source, {
    compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.CommonJS, esModuleInterop: false },
  }).outputText;
}

const EPILOGUE = `
;(function () {
  var m = module.exports;
  var main = typeof m.default === "function" ? m.default : typeof m.main === "function" ? m.main : (typeof globalThis.main === "function" ? globalThis.main : undefined);
  if (!main) { globalThis.__error = "workflow must export main(args, workflow) or a default function"; return; }
  Promise.resolve().then(function () { return main(globalThis.__args, workflow); }).then(
    function (v) { globalThis.__result = JSON.stringify({ v: v === undefined ? null : v }); },
    function (e) { globalThis.__error = String(e && e.stack ? e.message + "\\n" + e.stack : e); }
  );
})();
`;

export type StepOptions = { cpuMs?: number; memoryBytes?: number };

export async function runWorkflowStep(compiledJs: string, args: unknown, journal: Journal, options: StepOptions = {}): Promise<StepResult> {
  const QuickJS = await getQuickJS();
  const runtime = QuickJS.newRuntime();
  runtime.setMemoryLimit(options.memoryBytes ?? 64 * 1024 * 1024);
  runtime.setInterruptHandler(shouldInterruptAfterDeadline(Date.now() + (options.cpuMs ?? 5000)));
  const vm = runtime.newContext();
  const pending: PendingCall[] = [];
  try {
    const bridge = vm.newFunction("__call", (keyH, kindH, argsH) => {
      const key = vm.getString(keyH);
      const kind = vm.getString(kindH);
      const entry = journal[key];
      if (entry) return vm.newString(JSON.stringify(entry.ok ? { done: true, ok: true, value: entry.value } : { done: true, ok: false, error: entry.error }));
      pending.push({ key, kind, args: JSON.parse(vm.getString(argsH)) });
      return vm.newString(JSON.stringify({ done: false }));
    });
    vm.setProp(vm.global, "__call", bridge);
    bridge.dispose();
    const argsHandle = vm.evalCode("(" + JSON.stringify(JSON.stringify(args ?? null)) + ")");
    const argsJson = vm.unwrapResult(argsHandle);
    const parsed = vm.unwrapResult(vm.evalCode("JSON.parse"));
    const argsValue = vm.unwrapResult(vm.callFunction(parsed, vm.undefined, argsJson));
    vm.setProp(vm.global, "__args", argsValue);
    argsJson.dispose(); parsed.dispose(); argsValue.dispose();

    const evaluated = vm.evalCode(WORKFLOW_PRELUDE + "\n" + compiledJs + "\n" + EPILOGUE, "workflow.js");
    if (evaluated.error) {
      const error = vm.dump(evaluated.error); evaluated.error.dispose();
      return { status: "failed", error: formatError(error), logs: [] };
    }
    evaluated.value.dispose();

    for (let guard = 0; guard < 100000; guard++) {
      const jobs = runtime.executePendingJobs();
      if (jobs.error) {
        const error = jobs.error.context.dump(jobs.error); jobs.error.dispose();
        return { status: "failed", error: formatError(error), logs: readLogs(vm) };
      }
      if (jobs.value === 0) break;
    }

    const logs = readLogs(vm);
    const phase = readGlobal(vm, "__phase") as string | undefined;
    const error = readGlobal(vm, "__error");
    if (typeof error === "string") return { status: "failed", error, logs, phase };
    const result = readGlobal(vm, "__result");
    if (typeof result === "string") return { status: "completed", value: (JSON.parse(result) as { v: unknown }).v, logs, phase };
    if (pending.length === 0) return { status: "failed", error: "workflow is blocked on a promise that no facade call will settle", logs, phase };
    return { status: "suspended", pending, logs, phase };
  } finally {
    vm.dispose();
    runtime.dispose();
  }
}

function readGlobal(vm: import("quickjs-emscripten").QuickJSContext, name: string): unknown {
  const handle = vm.getProp(vm.global, name);
  try { return vm.dump(handle); } finally { handle.dispose(); }
}
function readLogs(vm: import("quickjs-emscripten").QuickJSContext): string[] {
  const logs = readGlobal(vm, "__logs");
  return Array.isArray(logs) ? logs.map(String) : [];
}
function formatError(error: unknown): string {
  if (error && typeof error === "object") {
    const e = error as { name?: string; message?: string; stack?: string };
    return [e.name, e.message].filter(Boolean).join(": ") + (e.stack ? "\n" + e.stack : "");
  }
  return String(error);
}
