import { isAbsolute } from "node:path";
import type { Writable } from "node:stream";
import { z } from "zod";
import type { HarnessAdapter, HarnessEvent } from "./types/common.js";
import { AhapReadError, boundSessionRows, validSessionId, writeAhapFrame } from "./ahap-legacy-read.js";
import { controlMutation } from "./ahap-control.js";
import { efforts, taskClasses } from "./effort-tier-policy.js";

type Family = "v2" | "v22" | "codex" | "claude" | "browser" | "zcode";
const text = z.string().refine(validSessionId);
const cwd = text.refine(isAbsolute);
const limit = z.number().int().min(1).max(200);
const id = { id: text };
const stop = { ...id, inputId: text.optional() };
const continuation = { ...id, message: z.string().min(1).optional() };
const sessionOptions = z.strictObject({ includeMetrics: z.boolean().optional() });
export function sessionReadArgs(params: Record<string, unknown>): [string, { includeMetrics?: boolean }?] {
  const parsed = sessionOptions.optional().safeParse(params.options);
  if (!validSessionId(params.id) || !parsed.success) throw new AhapReadError(-32602, "invalid session id or options");
  return parsed.data === undefined ? [params.id] : [params.id, parsed.data];
}
const signatures = {
  isReady: {}, getExecutionProfile: {}, getSessionSnapshotReceipt: {}, listModels: {},
  readCompletionState: id, getNativeWorkspaceDirectory: id, getParent: id, listChildren: id,
  getCoordinationActiveTurnId: id, getSessionSettings: id, getServiceTier: id,
  getTranscript: id, getFirstUserMessage: id, getNativeMessageLinkage: id,
  getMessageAdmission: { ...id, inputId: text, cwd: cwd.optional() },
  getCoordinationMessageAdmission: { ...id, inputId: text },
  getCodexHistoryPage: { ...id, limit, cursor: text.optional() },
  getSessionMessagesPage: { ...id, limit: limit.optional() },
  validateTurnModel: { model: text }, readModelCatalog: { forceRefresh: z.boolean().optional() },
  findNamedSessions: { name: text, cwd },
  invalidateHistory: id, stopSession: stop, cancelTurn: stop, detach: id, terminate: id,
  unarchiveSession: id, resumeSession: id, recover: continuation, forkSession: continuation,
  renameSession: { ...id, options: z.strictObject({ title: text }) },
  compactSession: { ...id, options: z.strictObject({ inputId: text, expectedUserMessageId: text.optional() }) },
  setSessionPinned: { ...id, pinned: z.boolean() },
  setServiceTier: { ...id, tier: z.enum(["normal", "fast"]) },
  setPermissions: { ...id, options: z.strictObject({ mode: text.optional(), allowedTools: text.optional() })
    .refine(p => p.mode !== undefined || p.allowedTools !== undefined) },
  sendActiveMessage: { ...id, options: z.strictObject({
    message: z.string().min(1), inputId: text, queue: z.literal(false).optional(), steer: z.literal(true).optional(),
    activeTurnOnly: z.literal(true).optional(), model: text.optional(), origin: z.literal("automation").optional(),
    taskClass: z.enum(taskClasses).optional(), reasoningEffort: z.enum(efforts).optional(),
    latencySensitive: z.boolean().optional(), serviceTier: z.enum(["normal", "fast"]).optional(),
  }) },
  subscribeEvents: {},
} satisfies Partial<Record<keyof HarnessAdapter, z.ZodRawShape>>;
type Method = keyof typeof signatures;
export type ExtraPort = Partial<Pick<HarnessAdapter, Method | "controlCapabilities">>;

export function extraMethods(adapter: ExtraPort, family: Family): string[] {
  const caps = adapter.controlCapabilities;
  const methods: string[] = (Object.keys(signatures) as Method[]).filter(method => {
    if (typeof adapter[method] !== "function") return false;
    if (family === "v22" && !["listModels", "readModelCatalog", "findNamedSessions", "getTranscript",
      "getFirstUserMessage", "getNativeMessageLinkage", "getParent", "renameSession"].includes(method)) return false;
    if (family === "claude" && ["setPermissions", "cancelTurn", "stopSession", "resumeSession", "getCoordinationActiveTurnId"].includes(method)) return false;
    if (family === "v2" && ["recover", "resumeSession"].includes(method)) return false;
    if (family === "browser") {
      if (method === "setPermissions") return false;
      if (method === "listModels") return caps?.modelSwitch === true;
      if (method === "stopSession" || method === "cancelTurn") return caps?.cancelTurn === true;
    }
    switch (method) {
      case "subscribeEvents": return caps?.events !== false && (family !== "browser" || caps?.events === true);
      case "cancelTurn": return caps?.cancelTurn !== false;
      case "forkSession": return caps?.fork !== false;
      case "detach": return caps?.detach !== false;
      case "terminate": return caps?.terminate !== false;
      case "recover": return caps?.recover !== false;
      case "sendActiveMessage": return caps?.steer !== false;
      case "listChildren": return caps?.subagents !== false;
      default: return true;
    }
  });
  if (methods.includes("subscribeEvents")) methods.push("pollEvents");
  return methods;
}

export function extraMutation(method: string): boolean {
  return controlMutation(method) || ["invalidateHistory", "createSession", "createSessionWithOptions", "renameSession",
    "sendMessage", "sendActiveMessage", "stopSession", "cancelTurn", "detach", "terminate", "archiveSession",
    "unarchiveSession", "compactSession", "recover", "forkSession", "resumeSession", "setPermissions",
    "setServiceTier", "setSessionPinned", "pollEvents"].includes(method);
}

export function extraRequest(method: string, params: Record<string, unknown>, family?: Family): unknown[] {
  if (!Object.hasOwn(signatures, method)) throw new AhapReadError(-32601, "method not implemented");
  const shape = signatures[method as Method];
  const parsed = z.strictObject(shape).safeParse(params);
  if (!parsed.success || (family === "claude" && "id" in shape && !z.string().uuid().safeParse(params.id).success)) {
    throw new AhapReadError(-32602, `Invalid ${method} parameters`);
  }
  const values: Record<string, unknown> = parsed.data;
  if (method === "sendActiveMessage" && family === "v2" && (values.options as { origin?: string }).origin === "automation") {
    throw new AhapReadError(-32602, "Automatic OpenCode continuation requires synthetic Queue");
  }
  // Signature field order is positional TS argument order, independent of JSON key order.
  return Object.keys(shape).map(key => values[key]);
}

export function extraResponse(method: string, result: unknown): unknown {
  return method === "listChildren" || method === "findNamedSessions" ? boundSessionRows(result) : result ?? null;
}

export function activeOptions<T extends object>(options: T & { model?: string }, pinned: string, allowed?: string[], native?: string | null) {
  const model = allowed ? native : pinned;
  if (!model || (allowed && !allowed.includes(model)) || (options.model && options.model !== model)) {
    throw new AhapReadError(-32602, "model conflicts with protected instance route");
  }
  return { ...options, model };
}

type Batch = { events: HarnessEvent[]; dropped: number };
export async function* connectionLines(lines: AsyncIterable<string>, close: () => void) {
  try { yield* lines; } finally { close(); }
}

export function eventBatch(batch: Batch, event: HarnessEvent): Batch {
  // At most 64 x 48 KiB leaves room for the JSON-RPC envelope.
  if (Buffer.byteLength(JSON.stringify(event)) > 48 * 1024) return { ...batch, dropped: batch.dropped + 1 };
  return { events: [...batch.events.slice(-63), event], dropped: batch.dropped + Number(batch.events.length >= 64) };
}

export function extraSurface(adapter: ExtraPort, family: Family, output: Writable, instanceModel?: string, allowedModels?: string[]) {
  const methods = extraMethods(adapter, family);
  const pollOnly = process.env.AHAP_EVENT_DELIVERY === "poll";
  let closed = false;
  let batch: Batch = { events: [], dropped: 0 };
  let unsubscribe: (() => void) | undefined;
  const capabilities = {
    detach: methods.includes("detach"), terminate: methods.includes("terminate"), fork: methods.includes("forkSession"),
    events: methods.includes("subscribeEvents"), subagents: methods.includes("listChildren"), steer: methods.includes("sendActiveMessage"),
    resume: methods.includes("resumeSession"), recover: methods.includes("recover"),
  };
  return { methods, capabilities,
    close() { closed = true; const off = unsubscribe; unsubscribe = undefined; off?.(); },
    async call(method: string, params: Record<string, unknown>) {
      if (!methods.includes(method)) throw new AhapReadError(-32601, "method not implemented");
      if (method === "pollEvents") {
        if (Object.keys(params).length) throw new AhapReadError(-32602, "pollEvents takes no arguments");
        const result = batch;
        batch = { events: [], dropped: 0 };
        return result;
      }
      const args = extraRequest(method, params, family);
      if (method === "subscribeEvents") {
        unsubscribe ??= adapter.subscribeEvents!(event => {
          if (closed) return;
          try {
            batch = eventBatch(batch, event);
            if (!pollOnly) writeAhapFrame(output, { jsonrpc: "2.0", method: "event", params: event });
          } catch { batch.dropped++; }
        });
        return null;
      }
      if (method === "readModelCatalog") args.unshift(AbortSignal.timeout(30_000));
      if (method === "sendActiveMessage" && instanceModel) {
        const native = allowedModels ? (await adapter.getSessionSettings!(args[0] as string)).model : undefined;
        args[1] = activeOptions(args[1] as { model?: string }, instanceModel, allowedModels, native);
      }
      const result = await Reflect.apply(adapter[method as Method]!, adapter, args);
      return extraResponse(method, result);
    },
  };
}
