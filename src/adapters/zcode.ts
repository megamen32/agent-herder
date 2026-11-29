import { ZCODE_COLD_CONTINUATION, ZcodeColdContinuationError, readZcodeColdPreflight, assertZcodeColdPreflightUnchanged, assertZcodePreparedContinuation } from "./zcode-cold-continuation.js";
import { prepareZcodeContinuationSubscription } from "./zcode-v4-queue.js";
import { captureZcodeOwnedDraft, assertZcodeOwnedDraft, ZcodeOwnedDraftError, type ZcodeOwnedDraftProof } from "./zcode-owned-draft.js";
import { reserveCurrentTurnContext, currentTurnContextReceipt } from "../coordination-active-delivery.js";
import { randomUUID } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { resolve, join } from "node:path";
import {
  type AgentSession,
  type ControlResult,
  type CompactSessionOptions,
  type CreateSessionOptions,
  type HarnessAdapter,
  type HarnessCapabilities,
  type HarnessEvent,
  type ListSessionsOptions,
  type RawTranscriptExport,
  type SendMessageResult,
  type SendMessageOptions,
  type MessageAdmissionResult,
  type SessionSnapshotReceipt,
  type SessionMessageHistoryPage,
  type SessionMessagePart,
  type SessionMessageView,
  type SetPermissionsOptions,
  type HarnessPermissionState,
  localSessionHostId,
} from "../types/index.js";
import { ZcodeAppServerClient, type ZcodeClientLike } from "./zcode-protocol.js";
import { openZcodeQueueSnapshot, queueProcessingState, type ZcodeQueueProcessingState, type ZcodeResumeQueueOptions, type ZcodeResumeQueueResult } from './zcode-v4-queue.js';
import { readZcodeActiveCandidates, zcodeStoredTailCanBeActive } from "./zcode-active.js";
import {readZcodeOfficialRunning,connectZcodeOfficialWebSocket,type ZcodeOfficialRunning} from "./zcode-server-control.js";
import { readExistingZcodeRuntimeObservation } from "./zcode-runtime-observation.js";
import { readZcodeNativeTranscript, zcodeTranscriptFailure, ZcodeNativeTranscriptError, ZcodeTranscriptReadError, type ZcodeTranscriptFailureCode } from "./zcode-native-transcript.js";
import { lifecycleEntryFor, lifecycleStateFor, type SessionLifecycleSnapshot } from "../session-lifecycle.js";
import { getHumanStopStore } from "../human-stop-store.js";
import { ownedShutdownMatches, ownedZcodeActiveInput, zcodeRecoveryBoundaryCurrent, zcodeNativeAdmission } from "./zcode-recovery-boundary.js";
import { configuredGptAdminMcp } from "./zcode-gptadmin-mcp.js";
import { captureZcodeInput, validateRetainedInput, zcodeUndeliveredFence, zcodeRetainedAttemptReceipt, sameRetainedModel, type ZcodeRetainedInput } from "./zcode-undelivered.js";
import {workspaceInputBoundary, workspaceCrashCurrent, workspaceProcessProbe, nativeHookTurn, nativeOwnerCrashCurrent, nativeOwnerCancellationMatches, type NativeOwnerProof, type NativeHookTurn, type WorkspaceProcessProbe, type WorkspaceCrash, type WorkspaceProcess} from './zcode-workspace-lifecycle.js';
import { normalizeSendAdmission, normalizeQuotaResetAt, splitProviderModel, terminalQuotaFailure, type TerminalQuotaFailure } from "./quota-failure.js";

interface ZcodeWorkspaceRef {
  workspacePath: string;
  workspaceIdentity: string;
  /** Current zcode-server builds validate this key; older ones used workspaceIdentity. */
  workspaceKey: string;
}

interface ZcodeModelRef {
  providerId: string;
  modelId: string;
  options?: {
    reasoningLevel?: string;
  };
}

interface ZcodeLocalConfig {
  model?: Record<string, unknown>;
  provider?: Record<string, {
    name?: string;
    models?: Record<string, unknown>;
  }>;
}

interface ZcodeSessionInfo {
  sessionId: string;
  workspace?: { workspacePath?: string; workspaceIdentity?: string };
  parentSessionId?: string;
  traceId?: string;
  sessionKind?: string;
  title?: string;
  mode?: string;
  status?: string;
  model?: ZcodeModelRef;
  createdAt?: number | string;
  updatedAt?: number | string;
}

const HEALTH_SESSION_TOOL_ALLOWLIST = ["Bash", "Read", "Edit", "Write", "Glob", "Grep"] as const;

interface ZcodeMessage {
  info?: {
    messageId?: string;
    parentMessageId?: string;
    role?: string;
    time?: { created?: number | string };
    metadata?: Record<string, unknown>;
    semantics?: { origin?: string; kind?: string; source?: string };
    source?: string;
    synthetic?: boolean;
    visibility?: string;
    cost?: number;
  };
  parts?: Array<Record<string, unknown>>;
}

interface ZcodeSessionEvent {
  eventId?: string;
  sessionId?: string;
  turnId?: string;
  seq?: number;
  timestamp?: number | string;
  type?: string;
  payload?: Record<string, unknown>;
}

interface AutomationStopMarker {
  id: string;
  at: string;
  reason: "cancelled";
  turnId?: string;
}

interface LatestUserPrompt {
  id: string;
  at: string;
  turnId?: string;
  text?: string;
}

interface UserPromptCandidate extends LatestUserPrompt {
  seq?: number;
}

interface ZcodeSnapshot {
  session?: ZcodeSessionInfo;
  settings?: {
    model?: {
      current?: ZcodeModelRef;
      available?: Array<ZcodeModelRef | string>;
    };
    permission?: { mode?: string; rulesRevision?: number };
  };
  runtime?: { eventSeq?: number; stateRevision?: number; activeTurnId?: string; activeTurnKind?: string; pendingRequestIds?: string[]; contextUsage?: { used?: number; size?: number; cache?: { latestHitRate?: number; hitRate?: number; cacheReadTokens?: number; inputTokens?: number } } };
  messages?: ZcodeMessage[];
}

interface OwnedDraftEntry {
  proof: ZcodeOwnedDraftProof;
  generation: number;
  firstInputId?: string;
  pending: boolean;
  result?: SendMessageResult;
}

interface TurnStartResult {
  ok: boolean;
  error?: string;
  pending?: boolean;
  turnId?: string;
}

interface NativeTurnFailure {
  code?: string;
  type?: string;
  message?: string;
  status?: number;
  resetAt?: string;
}

interface ZcodeCommand {
  command: string;
  args: string[];
}

export interface ZcodeAdapterOptions {
  /** Owner background refresh only; query readers use its materialized snapshot. */
  readOfficialRunningTasks?:()=>Promise<ZcodeOfficialRunning>;
  /** Override the stdio app-server executable, primarily for tests. */
  command?: string;
  args?: string[];
  cwd?: string;
  modelIds?: string[];
  /** Inject a transport in tests or when embedding agent-herder. */
  client?: ZcodeClientLike;
  /** Optional persisted cross-workspace task index; injectable for tests. */
  tasksIndexDbPath?: string;
  /** Optional native session database; injectable for persisted identity tests. */
  localDbPath?: string;
  /** Bound for proving that an admitted prompt actually began a native turn. */
  turnStartTimeoutMs?: number;
  /** Isolated embedding/test boundary; production uses read-only /proc proof. */
  workspaceProcessProbe?: WorkspaceProcessProbe;
  controllerGenerationId?: string;
  persistNativeOwner?: (id:string,proof:NativeOwnerProof,current:()=>boolean)=>Promise<boolean>;
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" ? value as Record<string, unknown> : {};
}

function nativePermissionMode(snapshot: unknown): string | undefined {
  return nonEmptyString(record(record(record(snapshot).settings).permission).mode);
}

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value : undefined;
}

function timestamp(value: unknown, fallback = Date.now()): string {
  if (typeof value === "number" && Number.isFinite(value)) return new Date(value).toISOString();
  if (typeof value === "string" && value) {
    const parsed = Date.parse(value);
    if (!Number.isNaN(parsed)) return new Date(parsed).toISOString();
  }
  return new Date(fallback).toISOString();
}

function exactTimestamp(value: unknown): string | undefined {
  if (typeof value === "number" && Number.isFinite(value) && value > 0) return new Date(value).toISOString();
  if (typeof value === "string" && value.trim()) {
    const parsed = Date.parse(value);
    if (!Number.isNaN(parsed)) return new Date(parsed).toISOString();
  }
  return undefined;
}

const AGENT_HERDER_AUTOMATION_INPUT_PREFIX = "agent-herder:auto:";
const MAX_LATEST_USER_PROMPT_TEXT_LENGTH = 100_000;

function zcodeInputId(inputId: string, origin: "human" | "automation"): string {
  if (origin === "human" || inputId.startsWith(AGENT_HERDER_AUTOMATION_INPUT_PREFIX)) return inputId;
  return `${AGENT_HERDER_AUTOMATION_INPUT_PREFIX}${inputId}`;
}

function modelName(model: ZcodeModelRef | undefined): string | undefined {
  if (!model?.providerId || !model.modelId) return undefined;
  const reasoningLevel = model.options?.reasoningLevel;
  return `${model.providerId}/${model.modelId}${reasoningLevel ? `$${reasoningLevel}` : ""}`;
}

function modelNameFromCatalogEntry(value: unknown): string | undefined {
  if (typeof value === "string") return value;
  const entry = record(value);
  const ref = record(entry.ref) as unknown as ZcodeModelRef;
  return modelName(ref) || nonEmptyString(entry.label);
}

function parseModelName(value: string, currentProviderId?: string): ZcodeModelRef | undefined {
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  const separator = trimmed.indexOf("/");
  if (separator > 0) {
    const providerId = trimmed.slice(0, separator).trim();
    const modelAndReasoning = trimmed.slice(separator + 1);
    const reasoningSeparator = modelAndReasoning.indexOf("$");
    return {
      providerId,
      modelId: reasoningSeparator >= 0 ? modelAndReasoning.slice(0, reasoningSeparator) : modelAndReasoning,
      ...(reasoningSeparator >= 0 ? { options: { reasoningLevel: modelAndReasoning.slice(reasoningSeparator + 1) } } : {}),
    };
  }
  if (!currentProviderId) return undefined;
  return { providerId: currentProviderId, modelId: trimmed };
}

export function zcodeConfiguredModels(config: ZcodeLocalConfig): string[] {
  const result = Object.values(config.model ?? {})
    .filter((value): value is string => typeof value === "string" && value.trim().length > 0)
    .map((value) => value.trim());
  for (const [providerId, provider] of Object.entries(config.provider ?? {})) {
    const alias = provider.name?.trim() || providerId;
    for (const modelId of Object.keys(provider.models ?? {})) {
      result.push(`${alias}/${modelId}`);
    }
  }
  return [...new Set(result)];
}

export function resolveConfiguredZcodeModel(value: string, config: ZcodeLocalConfig): ZcodeModelRef | undefined {
  const separator = value.indexOf("/");
  if (separator <= 0) return undefined;
  const providerAlias = value.slice(0, separator).trim();
  const modelAndReasoning = value.slice(separator + 1);
  const reasoningSeparator = modelAndReasoning.indexOf("$");
  const modelId = reasoningSeparator >= 0 ? modelAndReasoning.slice(0, reasoningSeparator) : modelAndReasoning;
  for (const [providerId, provider] of Object.entries(config.provider ?? {})) {
    if (providerId !== providerAlias && provider.name?.trim().toLowerCase() !== providerAlias.toLowerCase()) continue;
    if (!Object.hasOwn(provider.models ?? {}, modelId)) continue;
    return {
      providerId,
      modelId,
      ...(reasoningSeparator >= 0 ? { options: { reasoningLevel: modelAndReasoning.slice(reasoningSeparator + 1) } } : {}),
    };
  }
  return undefined;
}

function mapStatus(status: unknown): AgentSession["status"] {
  switch (status) {
    case "running": return "running";
    case "waiting": return "needs_input";
    case "error": return "error";
    case "completed": return "stopped";
    case "paused":
    case "idle":
    default: return "idle";
  }
}

function textFromMessage(message: ZcodeMessage): string {
  return (message.parts ?? [])
    .filter((part) => part.type === "text" || part.type === "reasoning")
    .map((part) => typeof part.text === "string" ? part.text : "")
    .join("");
}

function hasActiveToolCall(messages: ZcodeMessage[]): boolean {
  let latestUserIndex = -1;
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    if (record(messages[index]?.info).role === "user") {
      latestUserIndex = index;
      break;
    }
  }
  const currentTurn = messages.slice(latestUserIndex + 1);
  return currentTurn.some((message) => (message.parts ?? []).some((part) => {
    if (part.type !== "tool") return false;
    const status = nonEmptyString(record(part.state).status)?.toLowerCase();
    return status === "running" || status === "pending" || status === "in_progress" || status === "in-progress";
  }));
}

function isInactiveSessionError(value: unknown): boolean {
  const message = value instanceof Error ? value.message : String(value ?? "");
  return /\bSession (?:is not active|not found):/i.test(message) || /\bnot active\b/i.test(message);
}

function terminalInactiveResult(sessionId: string, cause: unknown): { ok: false; error: string } {
  const message = cause instanceof Error ? cause.message : String(cause ?? "unknown native error");
  return {
    ok: false,
    error: `ZCode terminal inactive: session ${sessionId} could not be reattached by native resume (${message})`,
  };
}

function imagePart(ref: unknown, fileName?: unknown): SessionMessagePart[] {
  if (typeof ref !== "string") return [];
  const match = ref.match(/(?:^|\/)([a-f0-9]{64})\.(?:png|jpg|webp)$/);
  return match ? [{ type: "image", imageUrl: `/api/session-images/${match[1]}`, fileName: typeof fileName === "string" ? fileName : "Изображение" }] : [];
}
function mapMessagePart(part: Record<string, unknown>): SessionMessagePart[] {
  if (part.type === "file" && typeof part.mime === "string" && part.mime.startsWith("image/")) return imagePart(record(part.source).path ?? record(part.metadata).originalUrl ?? part.url, "Прикреплённое изображение");
  if (part.type === "image") return imagePart(part.ref ?? part.url, part.fileName);
  if (part.type === "text" && typeof part.text === "string") {
    return [{ type: "text", text: part.text }];
  }
  if (part.type === "reasoning" && typeof part.text === "string") {
    return [{ type: "thinking", text: part.text }];
  }
  if (part.type === "tool") {
    const state = record(part.state);
    const input = state.input;
    const name = typeof part.tool === "string" ? part.tool : undefined;
    const result: SessionMessagePart[] = [{ type: "tool_call", name, input }];
    if (state.status === "completed" && typeof state.output === "string") {
      result.push({ type: "tool_result", name, output: state.output });
    } else if (state.status === "error" && typeof state.error === "string") {
      result.push({ type: "tool_result", name, output: state.error, error: true });
    }
    return result;
  }
  return [];
}

export { mapMessage as mapZcodeHistoryMessage };

function mapMessage(message: ZcodeMessage, index: number): SessionMessageView {
  const info = record(message.info);
  const role = info.role === "user" || info.role === "assistant" ? info.role : "assistant";
  const nativeMessageId = nonEmptyString(info.messageId);
  const id = nativeMessageId || `zcode-message-${index + 1}`;
  const sourceCommandId = nonEmptyString(record(info.anchor).sourceCommandId);
  const inputId = nonEmptyString(record(info.metadata).inputId);
  const sessionId = nonEmptyString(info.sessionId);
  const parts = (message.parts ?? []).flatMap(mapMessagePart);
  if (Array.isArray(info.attachments)) for (const attachment of info.attachments) {
    const image = record(attachment); parts.push(...imagePart(image.ref, image.fileName));
  }
  const text = textFromMessage(message);
  return {
    id,
    ...(nativeMessageId ? { nativeMessageId } : {}),
    ...(sourceCommandId ? { sourceCommandId } : {}),
    ...(inputId ? { inputId } : {}),
    ...(sessionId ? { sessionId } : {}),
    role,
    timestamp: timestamp(record(info.time).created),
    text: text || undefined,
    parts,
  };
}

function sessionEventsFromPayload(payload: unknown): Array<Record<string, unknown>> {
  if (Array.isArray(payload)) return payload.filter((event): event is Record<string, unknown> => Boolean(event) && typeof event === "object");
  const events = record(payload).events;
  return Array.isArray(events)
    ? events.filter((event): event is Record<string, unknown> => Boolean(event) && typeof event === "object")
    : [];
}

function nativeSessionEvent(value: unknown): Record<string, unknown> | undefined {
  const root = record(value);
  if (root.type === "session.event" && root.event && typeof root.event === "object") return record(root.event);
  return typeof root.type === "string" && typeof root.eventId === "string" ? root : undefined;
}

function safeNativeFailureField(value: unknown, maxLength: number): string | undefined {
  const raw = nonEmptyString(value);
  if (!raw) return undefined;
  const redacted = raw
    .replace(/-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----/g, "[redacted-private-key]")
    .replace(/(authorization\s*:\s*bearer\s+)[^\s,;]+/gi, "$1[redacted]")
    .replace(/(bearer\s+)[^\s,;]+/gi, "$1[redacted]")
    .replace(/\b(?:sk|ghp|glpat|xox[baprs])-[-A-Za-z0-9_]{12,}\b/gi, "[redacted-secret]")
    .replace(/(["'])(api[_-]?key|access[_-]?token|refresh[_-]?token|token|secret|password|credential)\1\s*:\s*(["'])[^"'\r\n]*\3/gi, "$1$2$1:$3[redacted]$3")
    .replace(/\b(api[_-]?key|access[_-]?token|refresh[_-]?token|token|secret|password|credential)\s*[:=]\s*([^\s,;]+)/gi, "$1=[redacted]")
    .replace(/([?&](?:token|key|secret|password|signature)=)[^&\s]+/gi, "$1[redacted]")
    .replace(/[\u0000-\u001f\u007f]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  if (!redacted) return undefined;
  return redacted.length > maxLength ? `${redacted.slice(0, Math.max(0, maxLength - 3))}...` : redacted;
}

function nativeFailureCode(value: unknown): string | undefined {
  if (typeof value === "number" && Number.isSafeInteger(value)) return String(value);
  return nonEmptyString(value);
}

/** Structural read-only handle, so node:sqlite stays an optional dynamic import. */
type NativeSqliteReader = {
  prepare: (sql: string) => {
    get: (...parameters: (null | number | bigint | string | Uint8Array)[]) => unknown;
    all: () => unknown;
  };
};

function nativeTurnFailure(value: unknown): NativeTurnFailure | undefined {
  const envelope = record(value);
  const root = nativeSessionEvent(value) || envelope;
  const payload = record(root.payload);
  const errorValue = payload.error ?? root.error ?? envelope.error;
  const error = record(errorValue);
  const code = safeNativeFailureField(
    nativeFailureCode(error.code)
      || nativeFailureCode(error.type)
      || nativeFailureCode(error.name)
      || nativeFailureCode(payload.errorCode)
      || nativeFailureCode(root.errorCode),
    96,
  );
  const type = safeNativeFailureField(nonEmptyString(error.type) || nonEmptyString(error.name), 96);
  const message = safeNativeFailureField(
    typeof errorValue === "string"
      ? errorValue
      : nonEmptyString(error.message)
        || nonEmptyString(payload.errorMessage)
        || nonEmptyString(root.errorMessage),
    384,
  );
  const statusValue = error.status ?? error.statusCode ?? payload.statusCode ?? root.statusCode;
  const status = typeof statusValue === "number" && Number.isInteger(statusValue) ? statusValue : undefined;
  const resetAt = normalizeQuotaResetAt(error.resetAt) || normalizeQuotaResetAt(error.reset_at) || normalizeQuotaResetAt(payload.resetAt);
  return code || type || message || status !== undefined || resetAt
    ? { ...(code ? { code } : {}), ...(type ? { type } : {}), ...(message ? { message } : {}), ...(status !== undefined ? { status } : {}), ...(resetAt ? { resetAt } : {}) }
    : undefined;
}

function nativeTurnFailureDetail(value: unknown): string | undefined {
  const failure = nativeTurnFailure(value);
  if (!failure) return undefined;
  if (failure.code && failure.message) return `[${failure.code}] ${failure.message}`;
  return failure.message || `[${failure.code}]`;
}

function admittedNativeTurnFailure(sessionId: string, value: unknown): string {
  const detail = nativeTurnFailureDetail(value);
  return `ZCode принял запрос для ${sessionId}, но выполнение завершилось ошибкой.${detail ? ` Native failure: ${detail}` : ""}`;
}

function automationStopFromEvent(value: unknown): (AutomationStopMarker & { seq?: number }) | undefined {
  const event = nativeSessionEvent(value);
  if (!event || event.type !== "turn.completed") return undefined;
  if (record(event.payload).resultType !== "cancelled") return undefined;
  const id = nonEmptyString(event.eventId);
  const at = exactTimestamp(event.timestamp);
  if (!id || !at) return undefined;
  const turnId = nonEmptyString(event.turnId);
  const seq = typeof event.seq === "number" && Number.isInteger(event.seq) && event.seq >= 0 ? event.seq : undefined;
  return { id, at, reason: "cancelled", ...(turnId ? { turnId } : {}), ...(seq !== undefined ? { seq } : {}) };
}

function userPromptCandidate(message: ZcodeMessage, events: Array<Record<string, unknown>>): UserPromptCandidate | undefined {
  const info = record(message.info);
  const semantics = record(info.semantics);
  const metadata = record(info.metadata);
  const inputId = nonEmptyString(metadata.inputId);
  const id = nonEmptyString(info.messageId);
  const start = id ? events.map(nativeSessionEvent).find((event) => {
    const payload = record(event?.payload);
    return event?.type === "turn.started" && nonEmptyString(payload.messageId) === id;
  }) : undefined;
  const startPayload = record(start?.payload);
  const originMeta = record(startPayload.originMeta);
  if (info.role !== "user"
    || semantics.origin !== "real_user"
    || semantics.kind !== "user_prompt"
    || info.synthetic === true
    || info.visibility === "model-only"
    || nonEmptyString(info.source)
    || nonEmptyString(metadata.automationId)
    || nonEmptyString(metadata.offPeakTaskId)
    || nonEmptyString(startPayload.inputSource)
    || nonEmptyString(originMeta.automationId)
    || nonEmptyString(originMeta.offPeakTaskId)
    || (inputId && inputId.startsWith(AGENT_HERDER_AUTOMATION_INPUT_PREFIX))) return undefined;
  const at = exactTimestamp(record(info.time).created);
  if (!id || !at) return undefined;
  const seq = typeof start?.seq === "number" && Number.isInteger(start.seq) && start.seq >= 0 ? start.seq : undefined;
  const turnId = nonEmptyString(start?.turnId) || nonEmptyString(metadata.turnId);
  const text = textFromMessage(message);
  return {
    id,
    at,
    ...(turnId ? { turnId } : {}),
    ...(text.length <= MAX_LATEST_USER_PROMPT_TEXT_LENGTH ? { text } : {}),
    ...(seq !== undefined ? { seq } : {}),
  };
}

function latestExplicitUserPrompt(
  messages: ZcodeMessage[],
  events: Array<Record<string, unknown>>,
  generatedMessageIds: ReadonlySet<string> = new Set(),
): (LatestUserPrompt & { seq?: number }) | undefined {
  for (const message of [...messages].reverse()) {
    const candidate = userPromptCandidate(message, events);
    if (candidate && !generatedMessageIds.has(candidate.id)) {
      return candidate;
    }
  }
  return undefined;
}

function currentAutomationStop(events: Array<Record<string, unknown>>, latestPrompt?: LatestUserPrompt & { seq?: number }): AutomationStopMarker | undefined {
  for (const rawEvent of [...events].reverse()) {
    const marker = automationStopFromEvent(rawEvent);
    if (!marker) continue;
    const nativeSeq = (marker as AutomationStopMarker & { seq?: number }).seq;
    if (latestPrompt && ((nativeSeq !== undefined && latestPrompt.seq !== undefined && latestPrompt.seq > nativeSeq)
      || (latestPrompt.seq === undefined && Date.parse(latestPrompt.at) > Date.parse(marker.at)))) return undefined;
    const { seq: _seq, ...publicMarker } = marker as AutomationStopMarker & { seq?: number };
    return publicMarker;
  }
  return undefined;
}

function sessionInfoFromPayload(payload: unknown): ZcodeSessionInfo | undefined {
  const root = record(payload);
  const nested = record(root.session);
  const source = Object.keys(nested).length > 0 ? nested : root;
  const sessionId = nonEmptyString(source.sessionId);
  return sessionId ? {
    sessionId,
    workspace: record(source.workspace) as ZcodeSessionInfo["workspace"],
    parentSessionId: nonEmptyString(source.parentSessionId),
    traceId: nonEmptyString(source.traceId),
    sessionKind: nonEmptyString(source.sessionKind),
    title: typeof source.title === "string" ? source.title : undefined,
    mode: typeof source.mode === "string" ? source.mode : undefined,
    status: typeof source.status === "string" ? source.status : undefined,
    model: record(source.model) as unknown as ZcodeModelRef,
    createdAt: typeof source.createdAt === "number" || typeof source.createdAt === "string" ? source.createdAt : undefined,
    updatedAt: typeof source.updatedAt === "number" || typeof source.updatedAt === "string" ? source.updatedAt : undefined,
  } : undefined;
}

function mapSession(
  payload: unknown,
  fallbackCwd: string,
  fallbackTitle?: string,
  nativeEvents: Array<Record<string, unknown>> = [],
  nativeEventHistoryAvailable = false,
): AgentSession {
  const root = record(payload);
  const session = sessionInfoFromPayload(payload);
  if (!session) throw new Error("ZCode returned a session payload without sessionId");
  const workspace = record(session.workspace);
  const cwd = nonEmptyString(workspace.workspacePath) || fallbackCwd;
  const snapshot = root as ZcodeSnapshot;
  const messages = Array.isArray(snapshot.messages) ? snapshot.messages : [];
  const views = messages.map(mapMessage);
  const lastMessage = [...views].reverse().find((message) => message.text)?.text;
  const createdAt = typeof session.createdAt === "number" ? session.createdAt : Date.parse(String(session.createdAt ?? ""));
  const updatedAt = typeof session.updatedAt === "number" ? session.updatedAt : Date.parse(String(session.updatedAt ?? ""));
  const durationSec = Number.isFinite(createdAt) && Number.isFinite(updatedAt) && updatedAt >= createdAt
    ? (updatedAt - createdAt) / 1000
    : undefined;
  const pendingRequestIds = Array.isArray(record(root.runtime).pendingRequestIds)
    ? (record(root.runtime).pendingRequestIds as unknown[]).filter((id): id is string => typeof id === "string")
    : [];
  const costUsd = messages.reduce((sum, message) => sum + (typeof record(message.info).cost === "number" ? record(message.info).cost as number : 0), 0);
  const latestUserPrompt = latestExplicitUserPrompt(messages, nativeEvents);
  const automationStop = currentAutomationStop(nativeEvents, latestUserPrompt);
  const automationStopSequence = automationStop
    ? nativeEvents.map(nativeSessionEvent).find((event) => event?.eventId === automationStop.id)?.seq
    : undefined;
  const meta: Record<string, unknown> = {
    createdAt: Number.isFinite(createdAt) && createdAt > 0 ? new Date(createdAt).toISOString() : undefined,
    sessionKind: session.sessionKind,
    mode: session.mode,
    permissionMode: nonEmptyString(record(record(root.settings).permission).mode),
    permissionRulesRevision: typeof record(record(root.settings).permission).rulesRevision === "number"
      ? record(record(root.settings).permission).rulesRevision
      : undefined,
    traceId: session.traceId,
    parentSessionId: session.parentSessionId,
    workspaceIdentity: nonEmptyString(workspace.workspaceIdentity),
    pendingRequestIds,
    nativeStatus: session.status,
    nativeStateRevision: snapshot.runtime?.stateRevision,
    nativeActiveTurnId: snapshot.runtime?.activeTurnId,
    nativeActiveTurnKind: snapshot.runtime?.activeTurnKind,
    nativeContextUsage: snapshot.runtime?.contextUsage,
    nativeHumanMessageCount: messages.filter((message) => Boolean(userPromptCandidate(message, nativeEvents))).length,
    automationStop,
    automationStopSequence: typeof automationStopSequence === "number" ? automationStopSequence : undefined,
    automationStopHistoryAvailable: nativeEventHistoryAvailable,
    latestUserPrompt: latestUserPrompt ? {
      id: latestUserPrompt.id,
      at: latestUserPrompt.at,
      ...(latestUserPrompt.turnId ? { turnId: latestUserPrompt.turnId } : {}),
      ...(latestUserPrompt.text !== undefined ? { text: latestUserPrompt.text } : {}),
    } : undefined,
    latestUserPromptSequence: latestUserPrompt?.seq,
  };
  const rawStatus = mapStatus(session.status);
  // Preferred source: the hook-fed lifecycle registry observes real session
  // events (start/turn boundaries/end). Fallback: updatedAt recency, because
  // the tasks-index-backed status is stale for interactive TUI sessions —
  // it reports "idle" while a turn is literally executing (verified
  // 2026-09-05: live sessions at updatedAt age 5-78s vs a 1.6h gap to the
  // next one).
  const activeWindowMs = Number(process.env.AGENT_HERDER_ACTIVE_WINDOW_MS || 5 * 60 * 1000);
  const recentlyActive = Number.isFinite(updatedAt) && updatedAt > 0 && Date.now() - updatedAt < activeWindowMs;
  const recencyStatus = recentlyActive && !["stopped", "error", "archived", "needs_input"].includes(rawStatus)
    ? "running"
    : rawStatus;
  const lifecycle = lifecycleStateFor("zcode", session.sessionId);
  meta.hasActiveToolCall = lifecycle === "running" && hasActiveToolCall(messages);
  const nativeQuiet = Number.isSafeInteger(snapshot.runtime?.stateRevision)
    && !snapshot.runtime?.activeTurnId && !snapshot.runtime?.activeTurnKind
    && ["idle", "stopped"].includes(rawStatus);
  const status = pendingRequestIds.length > 0 ? "needs_input"
    : snapshot.runtime?.activeTurnId || snapshot.runtime?.activeTurnKind ? "running"
    : nativeQuiet ? rawStatus
    : lifecycle === "ended" ? "stopped"
    : lifecycle === "running" ? "running"
    : lifecycle === "idle" ? "idle"
    : recencyStatus;
  return {
    id: session.sessionId,
    harness: "zcode",
    status,
    title: session.title || fallbackTitle || "Untitled ZCode session",
    cwd,
    hostId: localSessionHostId(),
    lastActivity: timestamp(session.updatedAt ?? session.createdAt),
    model: modelName(record(record(root.settings).model).current as ZcodeModelRef) ?? modelName(session.model),
    needsPermission: pendingRequestIds.length > 0,
    permissionDetails: (() => {
      const pending = record(root.projection).pendingPermissions;
      const request = Array.isArray(pending) ? pending.map(record).find(p => pendingRequestIds.includes(String(p.requestId))) : undefined;
      return request ? {
        id: String(request.requestId), type: "permission",
        toolName: nonEmptyString(request.toolName),
        description: nonEmptyString(request.reason) || "ZCode ожидает разрешения на выполнение инструмента",
        // Tool inputs may contain credentials. Expose classification only.
        details: nonEmptyString(request.riskLevel),
      } : undefined;
    })(),
    messageCount: messages.length || undefined,
    costUsd: costUsd || undefined,
    durationSec,
    lastMessage,
    meta,
  };
}

function snapshotMessages(payload: unknown): ZcodeMessage[] {
  if (Array.isArray(payload)) return payload as ZcodeMessage[];
  const root = record(payload);
  if (Array.isArray(root.messages)) return root.messages as ZcodeMessage[];
  return [];
}

function nativeInputIdForTurn(snapshotValue: unknown, turn: NativeLastTurn | undefined): string | undefined {
  if (!turn?.userMessageId) return undefined;
  const user = snapshotMessages(snapshotValue).find((message) => nonEmptyString(record(message.info).messageId) === turn.userMessageId);
  return nonEmptyString(record(record(user?.info).metadata).inputId);
}

function snapshotConfirmsPromptTurnStarted(
  current: ZcodeSnapshot,
  baseline: ZcodeSnapshot,
  inputId: string,
  message: string,
  acceptedStateRevision: number | undefined,
): boolean {
  const currentRevision = current.runtime?.stateRevision;
  if (acceptedStateRevision !== undefined && currentRevision !== undefined && currentRevision < acceptedStateRevision) return false;

  const beforeMessages = baseline.messages ?? [];
  const messages = current.messages ?? [];
  const previousUserId = [...beforeMessages].reverse()
    .find((candidate) => record(candidate.info).role === "user");
  const previousUserMessageId = nonEmptyString(record(previousUserId?.info).messageId);
  const userMessage = [...messages].reverse().find((candidate) => {
    const info = record(candidate.info);
    if (info.role !== "user") return false;
    const messageId = nonEmptyString(info.messageId);
    if (!messageId || messageId === previousUserMessageId) return false;
    const metadataInputId = nonEmptyString(record(info.metadata).inputId);
    return metadataInputId ? metadataInputId === inputId : textFromMessage(candidate) === message;
  });
  if (!userMessage) return false;

  const userMessageId = nonEmptyString(record(userMessage.info).messageId);
  if (!userMessageId) return false;
  return messages.some((candidate) => {
    const info = record(candidate.info);
    return info.role === "assistant" && nonEmptyString(info.parentMessageId) === userMessageId;
  });
}

function normalizeZcodeTaskEvent(sessionId: string, payload: unknown): HarnessEvent | null {
  const envelope = record(payload);
  if (envelope.type === "snapshot") return null;
  const rawNativeEvent = nativeSessionEvent(payload);
  const root = rawNativeEvent || envelope;
  const nativeType = nonEmptyString(root.type) || "task.event";
  const lower = nativeType.toLowerCase();
  let kind: HarnessEvent["kind"];
  let status: AgentSession["status"] | undefined;
  if (/(task|turn).*(start|running|begin)/.test(lower)) { kind = "turn.started"; status = "running"; }
  else if (/(task|turn).*(complete|success|finish|done)/.test(lower)) { kind = "turn.completed"; status = "idle"; }
  else if (/(task|turn).*(error|fail)/.test(lower)) { kind = "turn.failed"; status = "error"; }
  else if (/permission.*(request|ask|pending)|elicitation.*request/.test(lower)) { kind = "permission.requested"; status = "needs_input"; }
  else if (/permission.*(response|resolve)|elicitation.*response/.test(lower)) { kind = "permission.resolved"; status = "running"; }
  else if (/message|text|reasoning|tool|delta|stream/.test(lower)) kind = "message.updated";
  else if (/session.*(closed|deleted)/.test(lower)) kind = "session.deleted";
  else kind = "session.updated";
  const payloadData = record(root.payload);
  const failure = kind === "turn.failed" ? nativeTurnFailure(payload) : undefined;
  const inputId = nonEmptyString(root.inputId) || nonEmptyString(payloadData.inputId) || nonEmptyString(envelope.inputId);
  const resultType = nonEmptyString(payloadData.resultType) || nonEmptyString(envelope.stopReason);
  const exactStop = rawNativeEvent ? automationStopFromEvent({ type: "session.event", event: rawNativeEvent }) : undefined;
  const legacyStopAt = exactTimestamp(envelope.timestamp);
  const legacyStopId = nonEmptyString(envelope.eventId) || nonEmptyString(envelope.turnId) || nonEmptyString(envelope.traceId) || inputId;
  const legacyStop = !rawNativeEvent && kind === "turn.completed" && resultType === "cancelled" && legacyStopAt && legacyStopId
    ? { id: legacyStopId, at: legacyStopAt, reason: "cancelled" as const, ...(nonEmptyString(envelope.turnId) ? { turnId: nonEmptyString(envelope.turnId) } : {}) }
    : undefined;
  const automationStop: AutomationStopMarker | undefined = exactStop
    ? { id: exactStop.id, at: exactStop.at, reason: exactStop.reason, ...(exactStop.turnId ? { turnId: exactStop.turnId } : {}) }
    : legacyStop;
  const eventTimestamp = rawNativeEvent?.timestamp ?? envelope.timestamp;
  const at = exactTimestamp(eventTimestamp) || new Date().toISOString();
  return {
    kind,
    harness: "zcode",
    sessionId,
    nativeType,
    status: automationStop ? "stopped" : status,
    at,
    data: {
      nativeType,
      ...([payloadData.executionKind, payloadData.kind, payloadData.turnKind].includes("compact") ? { maintenance: "compact" } : {}),
      ...(inputId ? { inputId } : {}),
      ...(resultType ? { nativeResultType: resultType } : {}),
      ...(nonEmptyString(rawNativeEvent?.eventId) ? { nativeEventId: nonEmptyString(rawNativeEvent?.eventId) } : {}),
      ...(nonEmptyString(rawNativeEvent?.turnId) || nonEmptyString(envelope.turnId)
        ? { turnId: nonEmptyString(rawNativeEvent?.turnId) || nonEmptyString(envelope.turnId) }
        : {}),
      ...(rawNativeEvent && typeof rawNativeEvent.seq === "number" ? { nativeEventSeq: rawNativeEvent.seq } : {}),
      ...(automationStop ? { automationStop } : {}),
      ...(nonEmptyString(payloadData.inputSource) ? { inputSource: nonEmptyString(payloadData.inputSource) } : {}),
      ...(nonEmptyString(payloadData.messageId) ? { messageId: nonEmptyString(payloadData.messageId) } : {}),
      ...(failure?.code ? { nativeErrorCode: failure.code } : {}),
      ...(failure?.type ? { nativeErrorType: failure.type } : {}),
      ...(failure?.message ? { nativeErrorMessage: failure.message } : {}),
      ...(failure?.status !== undefined ? { nativeErrorStatus: failure.status } : {}),
      ...(failure?.resetAt ? { nativeErrorResetAt: failure.resetAt } : {}),
    },
  };
}

function isLegacyNativeMessageSourceError(error: unknown): boolean {
  try {
    const issues: unknown = JSON.parse(error instanceof Error ? error.message : String(error));
    return Array.isArray(issues) && issues.length > 0 && issues.every(issue => {
      const value = record(issue), path = value.path;
      return value.code === "invalid_value" && Array.isArray(path) && path.length === 4
        && path[0] === "messages" && typeof path[1] === "number" && path[2] === "info" && path[3] === "source";
    });
  } catch { return false; }
}

function unsupported(operation: string): ControlResult {
  return { ok: false, error: `ZCode Protocol operation '${operation}' is not supported by the native app-server` };
}

export interface NativeTurnUsageRow {
  sessionId: string;
  turnId?: string;
  userMessageId?: string | null;
  status?: string;
  startedAt?: number;
  firstModelStartAt?: number | null;
  firstTokenAt?: number | null;
  completedAt?: number | null;
  durationMs?: number | null;
  toolCallCount?: number | null;
  retryable?: number | null;
  cancelledByUser?: number | null;
  contextExceeded?: number | null;
  errorType?: string | null;
  errorCode?: string | null;
  /** Per-request failure detail of the same turn. The aggregate turn_usage row
   * keeps only a placeholder code, while model_usage names the real reason. */
  modelErrorType?: string | null;
  errorMessage?: string | null;
}

export interface NativeLastTurn {
  turnId?: string;
  inputId?: string;
  status?: string;
  quotaFailure?: TerminalQuotaFailure;
  userMessageId?: string;
  sourceCommandId?: string;
  startedAt?: number;
  completedAt?: number;
  firstModelStartAt?: number;
  firstTokenAt?: number;
  durationMs?: number;
  toolCallCount?: number;
  retryable?: boolean;
  cancelledByUser?: boolean;
  contextExceeded?: boolean;
  errorType?: string;
  errorCode?: string;
  /** Real reason behind an aggregate error code, when the per-request receipt has one. */
  modelErrorType?: string;
  errorMessage?: string;
  rootSession?: boolean;
  pendingInput?: boolean;
  userMessageMatchesLatest?: boolean;
  assistantSucceeded?: boolean;
  progressedAfterFailure?: boolean;
  requiresHuman?: boolean;
  blockedReason?: string;
  /** Exact native runtime-shutdown evidence, or a detached remote SSH task still expected to run. Human-stop receipts remain authoritative. */
  transportLost?: boolean;
}

/**
 * Correlate a ZCode terminal event to the persisted native turn and exact
 * accepted user input before exposing quota-recovery evidence to the backend.
 */
export function zcodeQuotaFailureFromSnapshot(
  sessionId: string,
  snapshotValue: unknown,
  turn: NativeLastTurn | undefined,
  event?: HarnessEvent,
): TerminalQuotaFailure | undefined {
  if (!turn || (event && (event.harness !== "zcode" || event.kind !== "turn.failed" || event.sessionId !== sessionId))) return undefined;
  const data = record(event?.data);
  const nativeTurnId = nonEmptyString(turn.turnId);
  const eventTurnId = nonEmptyString(data.turnId);
  if (!nativeTurnId || (event && (!eventTurnId || eventTurnId !== nativeTurnId))) return undefined;
  if (!turn.userMessageId || !["error", "failed"].includes(turn.status ?? "")
    || turn.cancelledByUser === true || turn.pendingInput === true || turn.requiresHuman === true
    || turn.assistantSucceeded === true || turn.progressedAfterFailure === true) return undefined;

  const snapshot = record(snapshotValue) as ZcodeSnapshot;
  if (sessionInfoFromPayload(snapshotValue)?.sessionId !== sessionId) return undefined;
  const runtime = record(snapshot.runtime);
  if (nonEmptyString(runtime.activeTurnId) || nonEmptyString(runtime.activeTurnKind)
    || (Array.isArray(runtime.pendingRequestIds) && runtime.pendingRequestIds.length > 0)) return undefined;
  const nativeStatus = nonEmptyString(sessionInfoFromPayload(snapshotValue)?.status)?.toLowerCase();
  if (nativeStatus && !["idle", "error", "failed", "stopped", "completed"].includes(nativeStatus)) return undefined;

  const messages = snapshotMessages(snapshotValue);
  const turnUser = messages.find((message) => nonEmptyString(record(message.info).messageId) === turn.userMessageId);
  if (!turnUser || record(turnUser.info).role !== "user") return undefined;
  const messageInputId = nonEmptyString(record(record(turnUser.info).metadata).inputId);
  const eventInputId = nonEmptyString(data.inputId);
  if (!messageInputId || (event && (!eventInputId || eventInputId !== messageInputId))) return undefined;
  const latestUser = [...messages].reverse().find((message) => record(message.info).role === "user");
  if (nonEmptyString(record(record(latestUser).info).messageId) !== turn.userMessageId) return undefined;

  const failedAssistant = [...messages].reverse().find((message) => {
    const info = record(message.info);
    return info.role === "assistant" && nonEmptyString(info.parentMessageId) === turn.userMessageId;
  });
  const model = modelName(record(record(failedAssistant).info).model as ZcodeModelRef | undefined);
  const modelRef = splitProviderModel(model);
  if (!modelRef) return undefined;

  const modelErrorType = nonEmptyString(turn.modelErrorType);
  const eventCode = nonEmptyString(data.nativeErrorCode);
  return terminalQuotaFailure({
    terminal: true,
    status: turn.status as "error" | "failed",
    nativeTurnId,
    inputId: messageInputId,
    providerId: modelRef.providerId,
    modelId: modelRef.modelId,
    statusCode: typeof data.nativeErrorStatus === "number" ? data.nativeErrorStatus : undefined,
    // `turn_usage.error_code` can be a generic wrapper (UNKNOWN_ERROR) even
    // when the exact model_usage row retains the provider's quota response.
    ...(modelErrorType ? {} : { errorCode: eventCode || nonEmptyString(turn.errorCode) }),
    ...(modelErrorType ? { modelErrorType } : (nonEmptyString(data.nativeErrorType) ? { errorType: nonEmptyString(data.nativeErrorType) } : {})),
    errorMessage: nonEmptyString(turn.errorMessage) || nonEmptyString(data.nativeErrorMessage),
    resetAt: data.nativeErrorResetAt,
  });
}

/** Latest durable turn for one session, or undefined when the rows are stale
 * against a newer unconsumed user input. Deterministic on (startedAt,
 * completedAt, turnId) so duplicate timestamps cannot flip the winner.
 * Pure: the launcher must be able to reason about this without the DB. */
export function pickNativeLastTurn(rows: NativeTurnUsageRow[], lastInputAt?: number): NativeLastTurn | undefined {
  if (rows.length === 0) return undefined;
  let latest = rows[0]!;
  for (const row of rows.slice(1)) {
    const cl = latest.startedAt ?? 0, cc = latest.completedAt ?? 0;
    const rl = row.startedAt ?? 0, rc = row.completedAt ?? 0;
    if (rl > cl || (rl === cl && (rc > cc || (rc === cc && (row.turnId ?? "") > (latest.turnId ?? ""))))) latest = row;
  }
  const boundary = Math.max(latest.startedAt ?? 0, latest.completedAt ?? 0);
  if (typeof lastInputAt === "number" && lastInputAt > boundary) return undefined;
  return {
    ...(latest.turnId ? { turnId: latest.turnId } : {}),
    ...(latest.status ? { status: latest.status } : {}),
    ...(latest.userMessageId ? { userMessageId: latest.userMessageId } : {}),
    ...(typeof latest.startedAt === "number" && latest.startedAt > 0 ? { startedAt: latest.startedAt } : {}),
    ...(typeof latest.completedAt === "number" && latest.completedAt > 0 ? { completedAt: latest.completedAt } : {}),
    ...(typeof latest.firstModelStartAt === "number" && latest.firstModelStartAt > 0 ? { firstModelStartAt: latest.firstModelStartAt } : {}),
    ...(typeof latest.firstTokenAt === "number" && latest.firstTokenAt > 0 ? { firstTokenAt: latest.firstTokenAt } : {}),
    ...(typeof latest.durationMs === "number" && latest.durationMs > 0 ? { durationMs: latest.durationMs } : {}),
    ...(typeof latest.toolCallCount === "number" && latest.toolCallCount > 0 ? { toolCallCount: latest.toolCallCount } : {}),
    ...(latest.retryable === 0 || latest.retryable === 1 ? { retryable: latest.retryable === 1 } : {}),
    ...(latest.cancelledByUser === 0 || latest.cancelledByUser === 1 ? { cancelledByUser: latest.cancelledByUser === 1 } : {}),
    ...(latest.contextExceeded === 0 || latest.contextExceeded === 1 ? { contextExceeded: latest.contextExceeded === 1 } : {}),
    ...(latest.errorType ? { errorType: latest.errorType } : {}),
    ...(latest.errorCode ? { errorCode: latest.errorCode } : {}),
    ...(latest.modelErrorType ? { modelErrorType: latest.modelErrorType } : {}),
    ...(latest.errorMessage ? { errorMessage: latest.errorMessage } : {}),
  };
}

export interface PersistedZcodeStatusInput {
  rawStatus?: string;
  /** tasks-index updated_at in epoch ms. */
  tasksUpdatedAt: number;
  /** Native session DB time_updated in epoch ms; refreshed on every runtime
   * write, so a running turn keeps it current even when the tasks-index row
   * froze at prompt-submit time. */
  nativeUpdatedAt?: number;
  /** Hook-fed observed lifecycle, when the daemon has seen an event for this session. */
  lifecycle?: SessionLifecycleSnapshot;
  now: number;
  activeWindowMs: number;
}

/** Status for tasks-index-discovered sessions. Precedence: runtime error and
 * waiting states first, then hook-observed lifecycle while it is at least as
 * fresh as the last native write, then native/tasks recency ("writing right
 * now"), then the persisted task status. */
export function resolvePersistedZcodeStatus(input: PersistedZcodeStatusInput): AgentSession["status"] {
  const raw = input.rawStatus?.toLowerCase();
  if (raw === "error") return "error";
  if (raw === "waiting" || raw === "needs_input") return "needs_input";
  const native = typeof input.nativeUpdatedAt === "number" && input.nativeUpdatedAt > 0 ? input.nativeUpdatedAt : undefined;
  if (input.lifecycle && input.lifecycle.at + 1000 >= (native ?? 0)) {
    if (input.lifecycle.state === "ended") return "stopped";
    if (input.lifecycle.state === "idle") return "idle";
    // A running observation is a heartbeat, not a latch: trust it only while
    // fresh, so a crashed turn decays to idle instead of running for a day.
    if (input.now - input.lifecycle.at < input.activeWindowMs) return "running";
  }
  const lastActive = Math.max(input.tasksUpdatedAt, native ?? 0);
  const recentlyActive = lastActive > 0 && input.now - lastActive < input.activeWindowMs;
  if (recentlyActive && raw !== "completed") return "running";
  if (raw === "completed") return "stopped";
  return "idle";
}

function defaultCommand(): ZcodeCommand {
  const runtimeRoot = process.env.ZCODE_SERVER_RUNTIME_ROOT || join(homedir(), ".zcode", "server");
  const serverNode = process.env.ZCODE_SERVER_NODE || join(runtimeRoot, "node");
  const serverEntry = process.env.ZCODE_SERVER_ENTRY || join(runtimeRoot, "zcode-server.cjs");
  if (existsSync(serverNode) && existsSync(serverEntry)) {
    return { command: serverNode, args: [serverEntry] };
  }
  let args = ["app-server"];
  if (process.env.ZCODE_ARGS) {
    const parsed: unknown = JSON.parse(process.env.ZCODE_ARGS);
    if (!Array.isArray(parsed) || !parsed.every((arg) => typeof arg === "string")) {
      throw new Error("ZCODE_ARGS must be a JSON array of strings");
    }
    args = parsed;
  }
  return { command: process.env.ZCODE_BIN || "zcode", args };
}

/** ZCode adapter backed by the local stdio app-server, not the remote GUI relay. */
import { registerHarnessRuntimeCapabilities, type HarnessRuntimeCapabilities } from "../types/harness-runtime.js";

const RUNTIME_CAPS: HarnessRuntimeCapabilities = { autopilotDispatch: "returnNextGoal", hookDrivenStop: true, browserChat: false, autopilotEligible: true, localInject: false, humanStopObserver: true };
registerHarnessRuntimeCapabilities('zcode', RUNTIME_CAPS);
export class ZcodeAdapter implements HarnessAdapter {
  readonly type = "zcode" as const;
  readonly name = "ZCode";
  readonly runtimeCapabilities = RUNTIME_CAPS;
  readonly lazyStart = true;
  // Sessions live in workspace-scoped app-server storage that is readable
  // without starting a run; discovery must not wait for lazyStart. The
  // persisted listing reads the tasks-index/native DB directly and never
  // spawns the stdio app-server, so listings stay available even while the
  // lazy transport is not initialized (e.g. after a daemon restart with
  // autocontinue disabled — verified 2026-10-06: 656 sessions served while
  // isReady() was false). Explicit control actions still initialize on demand.
  readonly lazyDiscovery = true;
  readonly controlCapabilities: HarnessCapabilities = {
    imageInput: true, steer: true,
    cancelTurn: true,
    detach: true,
    resume: true,
    terminate: true,
    recover: true,
    fork: false,
    modelSwitch: true,
    subagents: true,
    events: true,
  };

  private readonly officialWebSocketSelected:boolean;
  private readonly readOfficialRunningTasks?:()=>Promise<ZcodeOfficialRunning>;
  private officialRunning?:ZcodeOfficialRunning;
  private officialNativeStates = new Map<string,{session:AgentSession;expiresAt:number;pid:number;generation:number}>();

  private async refreshOfficialNativeStates():Promise<void>{
    const snapshot=this.officialRunning;
    if(!snapshot||!this.nativeReadWithoutActivation)return;
    await Promise.all(snapshot.tasks.map(async task=>{
      const cached=this.officialNativeStates.get(task.sessionId);
      if(cached&&cached.expiresAt>Date.now()&&cached.pid===snapshot.pid&&cached.generation===snapshot.generation)return;
      try{await this.getSession(task.sessionId);}
      catch{
        const session:AgentSession={id:task.sessionId,harness:'zcode',cwd:resolve(task.workspacePath),hostId:localSessionHostId(),title:task.sessionId,status:'error',needsPermission:false,lastActivity:snapshot.observedAt,
          meta:{nativeStatus:'unknown',nativeReadError:'Не удалось прочитать текущее состояние существующей ZCode-сессии',activityEvidence:'zcode-native-state-unavailable'}};
        this.officialNativeStates.set(task.sessionId,{session,expiresAt:Date.parse(snapshot.expiresAt),pid:snapshot.pid,generation:snapshot.generation});
      }
    }));
  }
  get nativeReadWithoutActivation(): boolean { return this.officialWebSocketSelected; }
  private readonly cwd: string;
  private readonly modelIds: string[];
  private readonly client: ZcodeClientLike;
  private readonly useLocalConfig: boolean;
  private readonly allowLocalSessionHistory: boolean;
  private readonly localDbPath: string;
  private readonly useLocalTurnMetadata: boolean;
  private readonly tasksIndexDbPath?: string;
  private readonly turnStartTimeoutMs: number;
  private readonly persistedSessionIds = new Set<string>();
  private readonly desiredSessionTitles = new Map<string, string>();
  private readonly titlePersistenceTimers = new Map<string, NodeJS.Timeout>();
  private readonly queuedPrompts = new Map<string, Array<{ message: string; origin: "human" | "automation" }>>();
  private readonly queuedPromptTimers = new Map<string, NodeJS.Timeout>();
  private readonly queuedPromptFlushes = new Set<string>();
  private readonly turnStartWaiters = new Map<string, (result: TurnStartResult) => void>();
  private reportedEmptyTasksIndex = false;
  private readonly sessionWorkspaces = new Map<string, ZcodeWorkspaceRef>();
  private readonly sessionEventCursors = new Map<string, number>();
  private readonly locallyCancelledSessions = new Map<string, { requestedAt: number; turnId?: string }>();
  /** Read-after-write identity for sessions created before the task index catches up. */
  private readonly createdSessions = new Map<string, AgentSession>();
  /** Initial-input eligibility exists only in the instance that performed native create. */
  private readonly ownedDrafts = new Map<string, OwnedDraftEntry>();
  private ownedDraftGeneration = 0;
  private readonly eventListeners = new Set<(event: HarnessEvent) => void>();
  private readonly sessionEventUnsubscribers = new Map<string, () => void>();
  private readonly sessionEventTasks = new Set<Promise<void>>();
  private readonly observedActiveTurns = new Map<string, { turnId?: string; inputId?: string;
    knownOwnInputs?:Set<string>; hookStarted?:boolean;workspaceRuntime?:{process:WorkspaceProcess;sdkPid:number;generation:number;session:AgentSession};workspaceCrash?:WorkspaceCrash }>();
  private readonly workspaceProcessProbe:WorkspaceProcessProbe;
  private observingWorkspaceTurns=false;
  private readonly controllerGenerationId?:string;
  private readonly persistNativeOwner?:ZcodeAdapterOptions["persistNativeOwner"];
  private sessionSnapshotReceipt: SessionSnapshotReceipt = {
    exhaustive: false,
    observedAt: new Date(0).toISOString(),
    source: "zcode-tasks-index",
    reason: "not_observed",
  };
  private readonly ownedShutdownTurns = new Set<string>();
  private initialized = false;

  constructor(options: ZcodeAdapterOptions = {}) {
    this.workspaceProcessProbe=options.workspaceProcessProbe??workspaceProcessProbe;
    this.controllerGenerationId=options.controllerGenerationId;this.persistNativeOwner=options.persistNativeOwner;
    this.cwd = resolve(options.cwd || process.env.ZCODE_CWD || process.cwd());
    this.modelIds = options.modelIds ?? [];
    this.useLocalConfig = !options.client;
    this.allowLocalSessionHistory = this.useLocalConfig || options.localDbPath !== undefined;
    this.officialWebSocketSelected=this.useLocalConfig&&!options.command&&!process.env.ZCODE_SERVER_NODE&&existsSync(join(homedir(),".zcode/server/run/control.sock"));
    this.readOfficialRunningTasks=options.readOfficialRunningTasks??(this.useLocalConfig?()=>readZcodeOfficialRunning():undefined);
    this.useLocalTurnMetadata = this.useLocalConfig || options.localDbPath !== undefined;
    this.localDbPath = options.localDbPath ?? (process.env.ZCODE_DB_PATH || join(homedir(), ".zcode", "cli", "db", "db.sqlite"));
    this.turnStartTimeoutMs = options.turnStartTimeoutMs ?? 30_000;
    // An injected transport is an isolated embedding/test boundary: ambient
    // desktop paths must not silently merge unrelated live sessions into it.
    this.tasksIndexDbPath = options.tasksIndexDbPath
      ?? (this.useLocalConfig
        ? process.env.ZCODE_TASKS_INDEX_DB || join(homedir(), ".zcode", "v2", "tasks-index.sqlite")
        : undefined);
    if (options.client) {
      this.client = options.client;
    } else {
      const command = options.command || process.env.ZCODE_SERVER_NODE || defaultCommand().command;
      const args = options.args || (process.env.ZCODE_SERVER_NODE
        ? [process.env.ZCODE_SERVER_ENTRY || join(process.env.ZCODE_SERVER_RUNTIME_ROOT || join(homedir(), ".zcode", "server"), "zcode-server.cjs")]
        : defaultCommand().args);
      this.client = new ZcodeAppServerClient({
        connectWebSocket:this.officialWebSocketSelected?connectZcodeOfficialWebSocket:undefined,
        command,
        args,
        cwd: this.cwd,
        // standalone-server authority: the spawned app-server uses the CLI
        // provider registry (zcode login) instead of requiring a desktop
        // attachment — without it initialize reports provider_not_ready.
        env: { ZCODE_SERVICE_AUTHORITY_MODE: "standalone-server" },
      });
    }
    this.client.onDisconnect?.(() => {
      this.initialized = false;
      this.ownedDraftGeneration++;
      for (const [sessionId, identity] of this.observedActiveTurns) {
        if(identity.turnId)this.emitEvent({ kind: "process.disconnected", harness: "zcode", sessionId, nativeType: "transport-exit", data: { transport: "app-server-events", turnId:identity.turnId,inputId:identity.inputId } });
      }
      this.observedActiveTurns.clear();
      for (const unsubscribe of this.sessionEventUnsubscribers.values()) { try { unsubscribe(); } catch { /* already disconnected */ } }
      this.sessionEventUnsubscribers.clear();
      this.emitEvent({ kind: "process.disconnected", harness: "zcode", nativeType: "transport-exit", data: { transport: "app-server-events" } });
    });
  }

  async init(): Promise<void> {
    if (this.initialized) return;
    try {
      await this.client.start();
      const result = record(await this.callAgent("initialize", this.workspace()));
      if (result.available !== true) {
        // provider_not_ready only blocks session CREATION; discovery and
        // messaging of existing sessions (listSessions/sendPrompt) work —
        // degrade instead of failing the whole adapter.
        const reason = nonEmptyString(result.reason) || "ZCode app-server reported unavailable";
        console.error(`[agent-herder-zcode] app-server degraded: ${reason}`);
      }
      this.initialized = true;
      this.emitEvent({ kind: "process.connected", harness: "zcode", data: { transport: "app-server-events" } });
    } catch (error) {
      await this.client.close().catch(() => undefined);
      throw new Error(`Cannot initialize ZCode app-server: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  isReady(): boolean { return this.initialized; }

  /** Partial native observation: does not start transport or workspace runtime. */
  async observeExistingRuntime(sessionId: string, cwd: string) {
    return readExistingZcodeRuntimeObservation(this.client, this.workspace(cwd), sessionId);
  }

  getSessionSnapshotReceipt(): SessionSnapshotReceipt {
    return { ...this.sessionSnapshotReceipt };
  }

  private readonly queueResumeAttempts = new Map<string, Promise<ZcodeResumeQueueResult>>();

  private async openLoadedQueue(id: string) {
    if (!this.client.callIfReady) throw new Error('Existing native transport unavailable');
    const workspace=this.sessionWorkspaces.get(id) || this.workspace();
    const baseline=record(await this.client.callIfReady('zcode-agent','readSession',[{...workspace,sessionId:id,runtimePolicy:'existing-only',messageLimit:1}]));
    if (record(baseline.session).sessionId !== id) throw new Error('Exact loaded session unavailable');
    return openZcodeQueueSnapshot(this.client,{...workspace},id);
  }

  async getQueueProcessingState(id: string): Promise<ZcodeQueueProcessingState> {
    const subscription=await this.openLoadedQueue(id);
    try { return queueProcessingState(subscription.snapshot); } finally { await subscription.close(); }
  }

  /** Explicit user action only. This changes a persistent native session preference;
   * ordinary sendMessage must never invoke it. Stable IDs may only be queried after uncertainty. */
  async resumeQueueProcessing(id: string, options: ZcodeResumeQueueOptions): Promise<ZcodeResumeQueueResult> {
    const key=JSON.stringify([id,options.inputId]);
    const previous=this.queueResumeAttempts.get(key);
    if (previous) return previous;
    const attempt=this.resumeQueueProcessingOnce(id,options);
    this.queueResumeAttempts.set(key,attempt);
    return attempt;
  }

  private async resumeQueueProcessingOnce(id: string, options: ZcodeResumeQueueOptions): Promise<ZcodeResumeQueueResult> {
    const result=(status:ZcodeResumeQueueResult['status'],error:string,state?:ZcodeQueueProcessingState):ZcodeResumeQueueResult =>
      ({ok:false,status,inputId:options.inputId,error,...(state?{state}:{}),...(status==='unknown'?{nonRetryable:true}:{})});
    if (!options.inputId?.trim() || !Number.isSafeInteger(options.expectedRevision) || options.expectedRevision<0)
      return result('not-submitted','Требуется точный идентификатор действия и V4-ревизия.');
    let subscription: Awaited<ReturnType<typeof openZcodeQueueSnapshot>> | undefined, attempted=false;
    try {
      subscription=await this.openLoadedQueue(id);
      const baseline=subscription.snapshot, state=queueProcessingState(baseline);
      if (state.baseRevision!==options.expectedRevision) return result('stale-no-write','Очередь изменилась; обновите состояние.',state);
      if (!['completedSuccess','completedInterrupted','error'].includes(state.nativeState))
        return result('not-submitted','Возобновление доступно только для загруженной завершённой сессии.',state);
      if (!state.pendingCount) return result('not-submitted','Очередь пуста.',state);
      // Native setAutoDrain(true) always reevaluates the oldest queued item,
      // including a stalled queue whose persistent preference is already true.
      const queried=record(await subscription.call('queryConversationCommandsV4',{commands:[{sessionId:id,commandId:options.inputId}]}));
      const receipt=Array.isArray(queried.results)?queried.results.find((item:any)=>item.key?.sessionId===id&&item.key?.commandId===options.inputId):undefined;
      if (!receipt) return result('not-submitted','Native не подтвердил проверку идентификатора действия.',state);
      let ack:Record<string,any>;
      if (receipt.result==='unknown') {
        attempted=true;
        ack=record(await subscription.call('sendConversationCommandV4',{envelope:{commandId:options.inputId,clientId:'agent-herder',sessionId:id,
          type:'setAutoDrain',payload:{autoDrain:true},baseRevision:baseline.revision,baseLogEpoch:baseline.logEpoch,issuedAt:Date.now()}}));
      } else ack=record(receipt.result);
      if (ack.commandId!==options.inputId) return result('unknown','Квитанция относится к другому действию; повтор запрещён.');
      const fresh=queueProcessingState(await subscription.fresh());
      if (ack.status==='stale') return result('stale-no-write','Native отклонил устаревшую ревизию без записи.',fresh);
      if (['accepted','duplicate'].includes(String(ack.status)) && fresh.autoDrain && fresh.baseRevision>=baseline.revision
        && Number.isSafeInteger(ack.revisionAtDecision) && fresh.baseRevision>=ack.revisionAtDecision)
        return {ok:true,status:'accepted',inputId:options.inputId,state:fresh};
      return result('unknown','Обработка очереди не подтверждена свежим native состоянием; повтор запрещён.',fresh);
    } catch(error) {
      return result(attempted?'unknown':'not-submitted',error instanceof Error?error.message:String(error));
    } finally { await subscription?.close(); }
  }

  /** Operator-selected exact input only; no native load, provider or send. */
  captureRetainedInput(sessionId: string, inputId: string, cwd: string): ZcodeRetainedInput {
    return captureZcodeInput(this.localDbPath, sessionId, inputId, cwd);
  }

  canRetryRetainedInput(input: ZcodeRetainedInput): boolean {
    return zcodeUndeliveredFence(this.localDbPath, input, `${input.logicalInputId}:delivery-attempt:1`);
  }

  getRetainedInputAttempt(input: ZcodeRetainedInput, attemptId: string) {
    return zcodeRetainedAttemptReceipt(this.localDbPath, input, attemptId);
  }

  /** Exact payload path: bypass human release/injection, retain all Stop/native
   * identity/work guards. No resume or transport bootstrap occurs here. */
  async retryRetainedInput(input: ZcodeRetainedInput, attemptId: string): Promise<SendMessageResult> {
    const refused = (error: string): SendMessageResult => ({ ok: false, nonRetryable: true, notSubmitted: true, inputId: attemptId, error });
    let attempted = false;
    try {
      validateRetainedInput(input);
      if (attemptId !== `${input.logicalInputId}:delivery-attempt:1` || !this.client.callIfReady) return refused("Точная попытка или готовый native transport недоступны");
      const sdkPid = this.client.getOwnedProcessId?.();
      if (!sdkPid) return refused("Поколение собственного native transport неизвестно");
      const stops = getHumanStopStore();
      if (await stops.isHeld("zcode", input.sessionId)) return refused("Чат явно остановлен; сохранённый ввод не отправлен");
      const workspace = { ...this.workspace(input.cwd), sessionId: input.sessionId, runtimePolicy: "existing-only" };
      const identity = record(await this.client.callIfReady("zcode-agent", "getWorkspaceRuntimeIdentity", [workspace]));
      if (!Number.isSafeInteger(identity.processId) || identity.workspaceKey !== input.cwd || !Number.isSafeInteger(identity.generation)) return refused("Exact native runtime identity не подтверждена");
      const snapshot = record(await this.client.callIfReady("zcode-agent", "readSession", [{ ...workspace, messageLimit: 1 }]));
      const original = JSON.parse(input.nativePayload).intent;
      const eligibleSnapshot = (value: Record<string, unknown>): boolean => {
        const info = sessionInfoFromPayload(value), runtime = record(value.runtime), projection = record(value.projection);
        return info?.sessionId === input.sessionId && resolve(info.workspace?.workspacePath ?? "") === input.cwd && info.status === "idle"
          && !runtime.activeTurnId && !runtime.activeTurnKind && Array.isArray(runtime.pendingRequestIds) && runtime.pendingRequestIds.length === 0
          && Array.isArray(projection.activeToolCalls) && Array.isArray(projection.backgroundJobs)
          && projection.activeToolCalls.every(tool => ["completed", "failed", "denied"].includes(String(record(tool).status)))
          && projection.backgroundJobs.every(job => ["completed", "failed", "cancelled"].includes(String(record(job).status)))
          && sameRetainedModel(original.modelSelection, info.model) && original.mode === info.mode;
      };
      if (!eligibleSnapshot(snapshot)) return refused("В сессии есть работа, ожидание или изменённые/неизвестные настройки; повтор отложен");
      // Recheck the ready workspace generation, then the durable Stop after all
      // awaited native reads. The synchronous full DB fence is the final step.
      const freshIdentity = record(await this.client.callIfReady("zcode-agent", "getWorkspaceRuntimeIdentity", [workspace]));
      if (freshIdentity.processId !== identity.processId || freshIdentity.generation !== identity.generation
        || this.client.getOwnedProcessId?.() !== sdkPid) return refused("Поколение native runtime изменилось");
      const finalSnapshot = record(await this.client.callIfReady("zcode-agent", "readSession", [{ ...workspace, messageLimit: 1 }]));
      if (!eligibleSnapshot(finalSnapshot)) return refused("Во время проверки появилась работа или изменились настройки; повтор отложен");
      if (await stops.isHeld("zcode", input.sessionId)) return refused("Чат остановлен во время проверки; повтор запрещён");
      if (!zcodeUndeliveredFence(this.localDbPath, input, attemptId)) return refused("Новый ввод, работа или отсутствие точной квитанции запретили повтор");
      attempted = true;
      const ack = record(await this.client.callIfReady("zcode-agent", "sendConversationCommandV4", [{ ...workspace,
        envelope: { commandId: attemptId, clientId: "agent-herder", sessionId: input.sessionId, type: "sendText", issuedAt: Date.now(),
          payload: { text: input.text, requestedDelivery: "queue", modelSelection: original.modelSelection,
            mode: original.mode, planEnabled: original.planEnabled, ...(input.attachments.length ? {
            attachments: input.attachments.map(({ realPath: _realPath, contentBytes: _contentBytes, sha256: _sha256, ...file }) => file),
          } : {}) } },
      }]));
      const result = record(ack.result);
      if (ack.commandId !== attemptId || !["accepted", "duplicate"].includes(String(ack.status))
        || result.type !== "inputAccepted" || result.inputId !== attemptId || !["queue", "startNow"].includes(String(result.delivery))) {
        return { ok: false, inputId: attemptId, nonRetryable: true, admissionUnknown: true, error: "Native не подтвердил точную попытку; разрешена только проверка квитанции" };
      }
      // Native dedup keys by command ID, not payload/actor. A competing exact-ID
      // command may win after the pre-send fence; ACK alone cannot attribute it.
      const receipt = zcodeRetainedAttemptReceipt(this.localDbPath, input, attemptId);
      if (receipt.state !== "admitted") return { ok: false, admissionUnknown: true, nonRetryable: true, inputId: attemptId,
        error: "ACK не подтверждён точным native payload; разрешена только проверка квитанции" };
      return { ok: true, admitted: true, inputId: attemptId, pending: receipt.pending === true };
    } catch {
      return attempted ? { ok: false, admissionUnknown: true, nonRetryable: true, inputId: attemptId, error: "Ответ native не установлен; повторная отправка запрещена" }
        : refused("Проверка сохранённого ввода не завершена; отправка не выполнялась");
    }
  }

  subscribeEvents(handler: (event: HarnessEvent) => void): () => void {
    this.eventListeners.add(handler);
    if (this.initialized) queueMicrotask(() => handler({ kind: "process.connected", harness: "zcode", data: { transport: "app-server-events" } }));
    return () => { this.eventListeners.delete(handler); };
  }

  /** Checkpoint only this transport's observed, explicitly Herder-admitted
   * active turns; never starts/loads a session and never adopts Desktop work. */
  async checkpointOwnedRuntimeShutdown(): Promise<string[]> {
    const runtimePid = this.client.getOwnedProcessId?.();
    if (!runtimePid || !this.client.callIfReady) return [];
    const checkpointed: string[] = [];
    for (const [sessionId, identity] of this.observedActiveTurns) {
      if (!identity.turnId || !ownedZcodeActiveInput(this.localDbPath, sessionId,identity)) continue;
      const workspace = this.sessionWorkspaces.get(sessionId);
      if (!workspace) continue;
      try {
        const snapshot = record(await this.client.callIfReady('zcode-agent','readSession', [{...workspace,sessionId,runtimePolicy:'existing-only',messageLimit:1}]));
        const runtime = record(snapshot.runtime);
        if (runtime.herderSharedOwner === 'desktop') continue;
        if (sessionInfoFromPayload(snapshot)?.sessionId !== sessionId || runtime.activeTurnId !== identity.turnId
          || !Array.isArray(runtime.pendingRequestIds) || runtime.pendingRequestIds.length) continue;
        if (!ownedZcodeActiveInput(this.localDbPath, sessionId,identity)) continue;
        if (await getHumanStopStore().checkpointOwnedZcodeShutdown(sessionId, {
          turnId: identity.turnId, controllerPid: process.pid, runtimePid, at: Date.now(),
        })) { this.ownedShutdownTurns.add(`${sessionId}:${identity.turnId}`); checkpointed.push(sessionId); }
      } catch { /* Unknown observations remain unclaimed. */ }
    }
    return checkpointed;
  }

  async dispose(): Promise<void> {
    this.initialized = false;
    this.ownedDraftGeneration++;
    this.observedActiveTurns.clear();
    for (const timer of this.titlePersistenceTimers.values()) clearTimeout(timer);
    this.titlePersistenceTimers.clear();
    for (const timer of this.queuedPromptTimers.values()) clearTimeout(timer);
    this.queuedPromptTimers.clear();
    for (const resolveWaiter of this.turnStartWaiters.values()) {
      resolveWaiter({ ok: false, error: "ZCode adapter disposed before turn start confirmation" });
    }
    this.turnStartWaiters.clear();
    for (const unsubscribe of this.sessionEventUnsubscribers.values()) { try { unsubscribe(); } catch { /* best effort */ } }
    this.sessionEventUnsubscribers.clear();
    await Promise.allSettled([...this.sessionEventTasks]);
    await this.client.close();
    this.emitEvent({ kind: "process.disconnected", harness: "zcode", data: { transport: "app-server-events" } });
  }

  /** Existing supervisor snapshot tick observes only IDs accepted by THIS
   * adapter. No new timer, native spawn, or directory inventory is introduced. */
  private async observeAcceptedWorkspaceTurns():Promise<void>{
    if(this.observingWorkspaceTurns||!this.initialized||!this.useLocalTurnMetadata||!this.client.callIfReady)return;
    const sdkPid=this.client.getOwnedProcessId?.();if(!sdkPid)return;
    this.observingWorkspaceTurns=true;
    try{for(const [sessionId,entry]of this.observedActiveTurns){
      if(!entry.knownOwnInputs?.size||entry.workspaceCrash)continue;
      const workspace=this.sessionWorkspaces.get(sessionId);if(!workspace)continue;
      if(await getHumanStopStore().isHeld('zcode',sessionId))continue;
      let identity:Record<string,unknown>;
      try{identity=record(await this.client.callIfReady('zcode-agent','getWorkspaceRuntimeIdentity',[{...workspace,runtimePolicy:'existing-only'}]));}
      catch(error){
        if(record(error).code!=='ZCODE_AGENT_RUNTIME_UNAVAILABLE'||!entry.workspaceRuntime||!entry.turnId||!entry.inputId
          ||entry.workspaceRuntime.sdkPid!==sdkPid||this.client.getOwnedProcessId?.()!==sdkPid)continue;
        const boundary=workspaceInputBoundary(this.localDbPath,sessionId,entry.inputId,workspace.workspacePath);
        if(!boundary||boundary.finished||boundary.turnId!==entry.turnId
          ||!this.workspaceProcessProbe.gone(entry.workspaceRuntime.process)||await getHumanStopStore().isHeld('zcode',sessionId))continue;
        entry.workspaceCrash={...boundary,inputId:entry.inputId,cwd:workspace.workspacePath,runtime:entry.workspaceRuntime.process,sdkPid,at:Date.now()};
        this.emitEvent({kind:'process.disconnected',harness:'zcode',sessionId,nativeType:'owned-workspace-runtime-exit',
          data:{turnId:entry.turnId,inputId:entry.inputId,workspaceRuntimeLost:true}});
        continue;
      }
      if(identity.workspaceKey!==workspace.workspacePath||!Number.isSafeInteger(identity.processId)||!Number.isSafeInteger(identity.generation))continue;
      if(entry.workspaceRuntime&&(entry.workspaceRuntime.process.pid!==identity.processId||entry.workspaceRuntime.generation!==identity.generation))continue;
      const process=this.workspaceProcessProbe.capture(identity.processId as number,sdkPid,workspace.workspacePath);if(!process)continue;
      const previous=entry.workspaceRuntime?.process;
      if(previous&&previous.startTick!==process.startTick)continue;
      // A previously observed tool may detach/reparent/change PGID between
      // samples. Preserve its exact PID + start tick for this CLI generation.
      const descendants=new Map<string,{pid:number;startTick:string}>();
      for(const child of [...(previous?.descendants??[]),...process.descendants])descendants.set(`${child.pid}:${child.startTick}`,child);
      process.descendants=[...descendants.values()];
      let snapshot:ZcodeSnapshot;
      try{snapshot=await this.client.callIfReady('zcode-agent','readSession',[{...workspace,sessionId,runtimePolicy:'existing-only',messageLimit:1}]) as ZcodeSnapshot;}
      catch{continue;}
      if(record(snapshot.runtime).herderSharedOwner==='desktop')continue;
      if(sessionInfoFromPayload(snapshot)?.sessionId!==sessionId||this.client.getOwnedProcessId?.()!==sdkPid
        ||!Array.isArray(snapshot.runtime?.pendingRequestIds)||snapshot.runtime.pendingRequestIds.length
        ||await getHumanStopStore().isHeld('zcode',sessionId))continue;
      for(const inputId of entry.knownOwnInputs){
        const boundary=workspaceInputBoundary(this.localDbPath,sessionId,inputId,workspace.workspacePath);if(!boundary)continue;
        if(boundary.finished){
          // Hook primary owns success when installed; a failed/continue/absent
          // final hook must not be replaced with a generic "assistant exists".
          if(entry.hookStarted)continue;
          entry.knownOwnInputs.delete(inputId);
          if(entry.inputId===inputId){this.emitEvent({kind:'turn.completed',harness:'zcode',sessionId,nativeType:'owned-native-completion',data:{turnId:boundary.turnId,inputId}});entry.turnId=undefined;entry.inputId=undefined;entry.workspaceRuntime=undefined;}
          continue;
        }
        if(snapshot.runtime?.activeTurnId!==boundary.turnId||sessionInfoFromPayload(snapshot)?.status!=='running')continue;
        const first=entry.turnId!==boundary.turnId||!entry.workspaceRuntime;
        entry.turnId=boundary.turnId;entry.inputId=inputId;
        entry.workspaceRuntime={process,sdkPid,generation:identity.generation as number,session:mapSession(snapshot,workspace.workspacePath)};
        if(this.persistNativeOwner&&this.controllerGenerationId){
          const controller=this.workspaceProcessProbe.birth?.(globalThis.process.pid),sdk=this.workspaceProcessProbe.birth?.(sdkPid),service=this.workspaceProcessProbe.serviceOrigin?.();
          if(controller&&sdk&&service&&sdk.parentPid===controller.pid){
            const proof:NativeOwnerProof={service,generationId:this.controllerGenerationId,...boundary,inputId,cwd:workspace.workspacePath,controller,sdk,runtime:process,at:Date.now()};
            await this.persistNativeOwner(sessionId,proof,()=>{
              const current=workspaceInputBoundary(this.localDbPath,sessionId,inputId,workspace.workspacePath);
              return this.client.getOwnedProcessId?.()===sdkPid&&this.workspaceProcessProbe.birth?.(sdkPid)?.startTick===sdk.startTick
                &&this.workspaceProcessProbe.birth?.(process.pid)?.startTick===process.startTick
                &&!!current&&!current.finished&&current.turnId===proof.turnId&&current.userMessageId===proof.userMessageId;
            });
          }
        }
        if(first&&!entry.hookStarted)this.emitEvent({kind:'turn.started',harness:'zcode',sessionId,nativeType:'owned-native-active-snapshot',data:{turnId:boundary.turnId,inputId}});
      }
    }}finally{this.observingWorkspaceTurns=false;}
  }

  workspaceCrashRecoveryAllowed(id:string,turnId?:string,inputId?:string):boolean|undefined{
    const proof=this.observedActiveTurns.get(id)?.workspaceCrash;
    if(!proof)return undefined;
    return proof.turnId===turnId&&proof.inputId===inputId&&(proof.owner!==undefined||this.client.getOwnedProcessId?.()===proof.sdkPid)
      &&workspaceCrashCurrent(this.localDbPath,id,proof,this.workspaceProcessProbe);
  }
  /** Restore only an automatically persisted own pre-loss observation.
   * This performs no native load/start; caller must claim before resume. */
  restoreParentRuntimeLoss(id:string,proof:NativeOwnerProof,session:AgentSession):boolean{
    if(!this.controllerGenerationId||proof.generationId===this.controllerGenerationId
      ||session.cwd!==proof.cwd||!nativeOwnerCrashCurrent(this.localDbPath,id,proof,this.workspaceProcessProbe))return false;
    const crash:WorkspaceCrash={...proof,sdkPid:proof.sdk.pid,at:Date.now(),owner:proof};
    this.sessionWorkspaces.set(id,this.workspace(proof.cwd));
    this.observedActiveTurns.set(id,{turnId:proof.turnId,inputId:proof.inputId,knownOwnInputs:new Set([proof.inputId]),hookStarted:true,
      workspaceRuntime:{process:proof.runtime,sdkPid:proof.sdk.pid,generation:0,session},workspaceCrash:crash});
    return true;
  }
  getWorkspaceCrashBoundary(id:string):WorkspaceCrash|undefined{
    const proof=this.observedActiveTurns.get(id)?.workspaceCrash;
    return proof&&this.workspaceCrashRecoveryAllowed(id,proof.turnId,proof.inputId)?proof:undefined;
  }
  getNativeHookTurn(id:string,turnId:string,cwd:string):NativeHookTurn|null{
    return this.useLocalTurnMetadata?nativeHookTurn(this.localDbPath,id,turnId,resolve(cwd)):null;
  }
  registerNativeHookTurn(proof:NativeHookTurn):void{
    const current=this.getNativeHookTurn(proof.sessionId,proof.turnId,proof.cwd);
    if(current?.inputId!==proof.inputId||current.origin!=='automation')return;
    this.sessionWorkspaces.set(proof.sessionId,this.workspace(proof.cwd));
    const entry=this.observedActiveTurns.get(proof.sessionId)??{},known=entry.knownOwnInputs??new Set<string>();
    if(known.size<64)known.add(proof.inputId);
    this.observedActiveTurns.set(proof.sessionId,{...entry,...(entry.turnId!==proof.turnId?{workspaceRuntime:undefined,workspaceCrash:undefined}:{}),knownOwnInputs:known,turnId:proof.turnId,inputId:proof.inputId,hookStarted:true});
  }
  completeNativeHookTurn(proof:NativeHookTurn):void{
    const entry=this.observedActiveTurns.get(proof.sessionId);
    if(entry?.turnId===proof.turnId&&entry.inputId===proof.inputId)this.observedActiveTurns.delete(proof.sessionId);
  }

  private activeSessionReceipt: SessionSnapshotReceipt | null = null;

  getActiveSessionSnapshotReceipt(): SessionSnapshotReceipt | null { return this.activeSessionReceipt; }

  /** V4 native queue admission; this does not promise current-turn CAS. */
  getOfficialMeshAdmission():"official-ws-v4"|undefined {
    return this.officialWebSocketSelected&&this.officialRunning&&Date.parse(this.officialRunning.expiresAt)>Date.now()?'official-ws-v4':undefined;
  }

  private officialOverlay(sessions:AgentSession[]):AgentSession[]{
    const snapshot=this.officialRunning;if(!snapshot)return sessions;
    const rows=new Map(sessions.map(s=>[s.id,s]));
    for(const task of snapshot.tasks){
      this.sessionWorkspaces.set(task.sessionId,{workspacePath:resolve(task.workspacePath),workspaceIdentity:task.workspaceIdentity??resolve(task.workspacePath),workspaceKey:task.workspaceIdentity??resolve(task.workspacePath)});
      const old=rows.get(task.sessionId);
      rows.set(task.sessionId,{...old,id:task.sessionId,harness:'zcode',title:old?.title??task.sessionId,
        cwd:resolve(task.workspacePath),hostId:localSessionHostId(),status:'running',needsPermission:false,
        lastActivity:snapshot.observedAt,meta:{...old?.meta,workspaceIdentity:task.workspaceIdentity,
          activityEvidence:'zcode-official-supervisor-running-tasks',activityObservedAt:snapshot.observedAt,activityExpiresAt:snapshot.expiresAt,
          nativeRuntimePid:snapshot.pid,nativeRuntimeGeneration:snapshot.generation,...(task.parentSessionId?{parentSessionId:task.parentSessionId}:{}),nativeParentKnown:task.parentKnown??false,
          nativeActivityFresh:Date.parse(snapshot.expiresAt)>Date.now(),nativeExecutor:'official-server',deliveryRoute:this.officialWebSocketSelected?'official-server-ws':'official-server-unverified'}});
      const native=this.officialNativeStates.get(task.sessionId);
      if(native&&native.expiresAt>Date.now()&&native.pid===snapshot.pid&&native.generation===snapshot.generation){
        const row=rows.get(task.sessionId)!;
        rows.set(task.sessionId,{...row,...native.session,meta:{...row.meta,...native.session.meta}});
      }
    }
    return [...rows.values()];
  }

  async listActiveSessions(): Promise<AgentSession[]> {
    this.activeSessionReceipt = null;
    let officialUnavailable=false;
    if(this.readOfficialRunningTasks){try{this.officialRunning=await this.readOfficialRunningTasks();}catch{officialUnavailable=true;}}
    const stored = await this.listPersistedSessions({});
    const officialIds=new Set(this.officialRunning?.tasks.map(t=>t.sessionId)??[]);
    const candidates = stored.filter(session => !officialIds.has(session.id)&&(session.status === "running" || session.status === "needs_input"));
    let active:AgentSession[]=[];let candidateUnavailable=false;
    try{active=await readZcodeActiveCandidates(candidates, session => this.observeExistingRuntime(session.id, session.cwd));}catch{candidateUnavailable=true;}
    await this.refreshOfficialNativeStates();
    const official=this.officialOverlay(stored).filter(row=>officialIds.has(row.id));
    this.activeSessionReceipt = { exhaustive: false, observedAt: new Date().toISOString(),
      source: "zcode-existing-native-runtime+official-supervisor", reason: officialUnavailable?'official_supervisor_unavailable':candidateUnavailable?'existing_runtime_candidates_partial':"known_task_candidates_only_loaded_identity_coverage_unknown" };
    return [...active,...official];
  }

  async listSessions(options: ListSessionsOptions = {}): Promise<AgentSession[]> {
    await this.observeAcceptedWorkspaceTurns();
    const persisted = await this.listPersistedSessions(options);
    const created = [...this.createdSessions.values()].filter((session) => !options.cwd || session.cwd === resolve(options.cwd));
    const mergeCreated = async (sessions: AgentSession[]): Promise<AgentSession[]> => {
      await this.refreshOfficialNativeStates();
      const merged = new Map(sessions.map((session) => [session.id, session]));
      for (const session of created) if (!merged.has(session.id)) merged.set(session.id, session);
      return this.officialOverlay([...merged.values()]).filter(s=>!options.cwd||s.cwd===resolve(options.cwd)).sort((left, right) => Date.parse(right.lastActivity) - Date.parse(left.lastActivity));
    };
    if (!options.cwd && persisted.length === 0 && !this.reportedEmptyTasksIndex) {
      this.reportedEmptyTasksIndex = true;
      console.error(`[agent-herder] ZCode tasks-index returned no sessions (local=${this.useLocalConfig}, path=${this.tasksIndexDbPath || "unset"})`);
    }
    // The tasks index is the authoritative cross-workspace directory. Do not
    // turn a dashboard refresh into N live app-server workspace calls merely
    // because a prior resume made the transport ready. Scoped callers may
    // still request one workspace and receive a live overlay below.
    if ((!options.cwd && persisted.length > 0) || (this.useLocalConfig && !this.isReady())) return mergeCreated(persisted);
    const rows: Array<{ workspace: ZcodeWorkspaceRef; row: unknown }> = [];
    for (const workspace of await this.workspaceCandidates(options.cwd)) {
      try {
        const result = await this.callAgent("listSessions", {
          ...workspace,
          includeArchived: false,
          limit: 200,
        });
        const list = Array.isArray(result)
          ? result
          : (Array.isArray(record(result).sessions) ? record(result).sessions as unknown[] : []);
        for (const row of list) rows.push({ workspace, row });
      } catch {
        // A workspace the app-server cannot serve (e.g. provider_not_ready
        // creation-only paths) must not hide the other workspaces.
      }
    }
    const seen = new Set<string>();
    const sessions = new Map(persisted.map((session) => [session.id, session]));
    for (const { workspace, row } of rows) {
      const info = sessionInfoFromPayload(row);
      if (!info) throw new Error("ZCode returned an invalid listSessions entry");
      if (seen.has(info.sessionId)) continue;
      seen.add(info.sessionId);
      const rowWorkspace = this.workspace(nonEmptyString(record(info.workspace).workspacePath) || workspace.workspacePath);
      this.sessionWorkspaces.set(info.sessionId, rowWorkspace);
      let mapped = mapSession(row, rowWorkspace.workspacePath);
      if (!mapped.lastMessage) {
        try {
          const snapshot = await this.readSnapshot(info.sessionId, rowWorkspace, 1);
          mapped = mapSession(snapshot, rowWorkspace.workspacePath, mapped.title);
        } catch {
          // A list row is still useful when a historical snapshot cannot be read.
        }
      }
      sessions.set(mapped.id, mapped);
    }
    return mergeCreated([...sessions.values()]);
  }

  async findNamedSessions(name: string, cwd: string): Promise<AgentSession[]> {
    const normalizedCwd = resolve(cwd);
    const sessions = await this.listSessions({ cwd: normalizedCwd });
    return sessions.filter((session) => session.cwd === normalizedCwd && (
      session.title === name || this.desiredSessionTitles.get(session.id) === name
    ));
  }

  private async listPersistedSessions(options: ListSessionsOptions): Promise<AgentSession[]> {
    const shutdownProofs = await getHumanStopStore().ownedZcodeShutdowns();
    for (const proof of shutdownProofs) this.ownedShutdownTurns.add(`${proof.sessionId}:${proof.turnId}`);
    this.sessionSnapshotReceipt = {
      exhaustive: false,
      observedAt: new Date().toISOString(),
      source: "zcode-tasks-index",
      reason: "snapshot_in_progress",
    };
    if (!this.tasksIndexDbPath) {
      this.sessionSnapshotReceipt = {
        ...this.sessionSnapshotReceipt,
        observedAt: new Date().toISOString(),
        reason: "tasks_index_unconfigured",
      };
      return [];
    }
    try {
      const dbPath = this.tasksIndexDbPath;
      if (!existsSync(dbPath)) {
        this.sessionSnapshotReceipt = {
          ...this.sessionSnapshotReceipt,
          observedAt: new Date().toISOString(),
          reason: "tasks_index_missing",
        };
        return [];
      }
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(dbPath, { readOnly: true });
      try {
        const columns = db.prepare("pragma table_info(tasks)").all() as Array<{ name?: string }>;
        const pinnedColumn = columns.some((column) => column.name === "pinned") ? "pinned" : "0 as pinned";
        const workspaceIdentityColumn = columns.some((column) => column.name === "workspace_identity")
          ? "workspace_identity"
          : "null as workspace_identity";
        const workspaceKeyColumn = columns.some((column) => column.name === "workspace_key")
          ? "workspace_key"
          : "null as workspace_key";
        type PersistedTaskRow = {
          task_rowid: number;
          task_id: string;
          workspace_path?: string;
          workspace_identity?: string | null;
          workspace_key?: string | null;
          title?: string;
          task_status?: string;
          model?: string | null;
          created_at?: number;
          updated_at?: number;
          pinned?: number;
        };
        const pageSize = 500;
        const rows: PersistedTaskRow[] = [];
        const page = db.prepare(`
          select rowid as task_rowid, task_id, workspace_path, ${workspaceIdentityColumn}, ${workspaceKeyColumn},
                 title, task_status, model, created_at, updated_at, ${pinnedColumn}
          from tasks
          where coalesce(deleted, 0) = 0 and coalesce(archived, 0) = 0
          order by updated_at desc, task_id asc, workspace_path asc, rowid asc
          limit ? offset ?
        `);
        db.exec("begin");
        try {
          for (let offset = 0; ; offset += pageSize) {
            const next = page.all(pageSize, offset) as PersistedTaskRow[];
            rows.push(...next);
            if (next.length < pageSize) break;
          }
          db.exec("commit");
        } catch (error) {
          db.exec("rollback");
          throw error;
        }

        const nativeSessions = new Map<string, { directory?: string; workspaceIdentity?: string; timeUpdated?: number; parentId?: string | null; rootKnown: boolean; lastTurn?: NativeLastTurn; ongoingAssistantAt?: number }>();
        let nativeCanonicalizationError: string | undefined;
        if (existsSync(this.localDbPath)) {
          try {
            const nativeDb = new DatabaseSync(this.localDbPath, { readOnly: true });
            try {
              nativeDb.exec("begin");
              const nativeColumns = nativeDb.prepare("pragma table_info(session)").all() as Array<{ name?: string }>;
              const names = new Set(nativeColumns.map((column) => column.name));
              if (names.has("id") && names.has("directory")) {
                const workspaceIdentity = names.has("workspace_id") ? "workspace_id" : "null as workspace_id";
                const timeUpdatedExpr = names.has("time_updated") ? "time_updated" : "null as time_updated";
                const parentIdExpr = names.has("parent_id") ? "parent_id" : "null as parent_id";
                const nativeRows = nativeDb.prepare(`select id, directory, ${workspaceIdentity}, ${timeUpdatedExpr}, ${parentIdExpr} from session`).all() as Array<{
                  id: string;
                  directory?: string;
                  workspace_id?: string | null;
                  time_updated?: number | null;
                  parent_id?: string | null;
                }>;
                for (const row of nativeRows) {
                  nativeSessions.set(row.id, {
                    rootKnown: names.has("parent_id"),
                    parentId: row.parent_id,
                    directory: nonEmptyString(row.directory),
                    workspaceIdentity: nonEmptyString(row.workspace_id),
                    timeUpdated: typeof row.time_updated === "number" && row.time_updated > 0 ? row.time_updated : undefined,
                  });
                }
                // Readonly recovery evidence for the autocontinue launcher:
                // the newest durable turn per session from turn_usage
                // (completed/cancelled alone is not interruption;
                // cancelled_by_user is a strict human stop) plus the newest
                // session_input timestamp, so a turn record that is stale
                // against a newer unconsumed user prompt is excluded.
                const nativeTableNames = new Set((nativeDb.prepare("select name from sqlite_master where type = 'table'").all() as Array<{ name?: string }>).map((table) => table.name));
                const nativeTurnRowsBySession = new Map<string, NativeTurnUsageRow[]>();
                if (nativeTableNames.has("turn_usage")) {
                  const turnColumns = new Set((nativeDb.prepare("pragma table_info(turn_usage)").all() as Array<{ name?: string }>).map((column) => column.name));
                  const requiredTurnColumns = ["session_id", "turn_id", "status", "started_at"];
                  const optionalTurnColumn = (column: string, alias: string, type: "number" | "string") => {
                    if (!turnColumns.has(column)) return `null as ${alias}`;
                    return type === "number"
                      ? `cast(${column} as integer) as ${alias}`
                      : `cast(${column} as text) as ${alias}`;
                  };
                  if (requiredTurnColumns.every((column) => turnColumns.has(column))) {
                    const nativeTurnStatement = nativeDb.prepare(`
                      select session_id as session_id, turn_id as turn_id,
                             ${optionalTurnColumn("user_message_id", "user_message_id", "string")},
                             status as status,
                             cast(started_at as integer) as started_at,
                             ${optionalTurnColumn("first_model_start_at", "first_model_start_at", "number")},
                             ${optionalTurnColumn("first_token_at", "first_token_at", "number")},
                             ${optionalTurnColumn("completed_at", "completed_at", "number")},
                             ${optionalTurnColumn("duration_ms", "duration_ms", "number")},
                             ${optionalTurnColumn("tool_call_count", "tool_call_count", "number")},
                             ${optionalTurnColumn("retryable", "retryable", "number")},
                             ${optionalTurnColumn("cancelled_by_user", "cancelled_by_user", "number")},
                             ${optionalTurnColumn("context_exceeded", "context_exceeded", "number")},
                             ${optionalTurnColumn("error_type", "error_type", "string")},
                             ${optionalTurnColumn("error_code", "error_code", "string")}
                      from turn_usage
                      where (session_id, turn_id) in (
                        select value, (select turn_id from turn_usage
                          where session_id = target.value
                          order by started_at desc, ${turnColumns.has("completed_at") ? "completed_at" : "0+0"} desc, turn_id desc limit 1)
                        from json_each(?) as target
                      )
                    `);
                    const taskIds = [...new Set(rows.map((task) => task.task_id))];
                    const nativeTurnRows: Array<Record<string, unknown>> = [];
                    for (let offset = 0; offset < taskIds.length; offset += 200) {
                      nativeTurnRows.push(...nativeTurnStatement.all(JSON.stringify(taskIds.slice(offset, offset + 200))) as Array<Record<string, unknown>>);
                    }
                    for (const row of nativeTurnRows) {
                      const sessionId = typeof row.session_id === "string" ? row.session_id : "";
                      if (!sessionId) continue;
                      const group = nativeTurnRowsBySession.get(sessionId) ?? [];
                      group.push({
                        sessionId,
                        turnId: typeof row.turn_id === "string" ? row.turn_id : undefined,
                        userMessageId: typeof row.user_message_id === "string" ? row.user_message_id : null,
                        status: typeof row.status === "string" ? row.status : undefined,
                        startedAt: typeof row.started_at === "number" ? row.started_at : undefined,
                        firstModelStartAt: typeof row.first_model_start_at === "number" ? row.first_model_start_at : null,
                        firstTokenAt: typeof row.first_token_at === "number" ? row.first_token_at : null,
                        completedAt: typeof row.completed_at === "number" ? row.completed_at : null,
                        durationMs: typeof row.duration_ms === "number" ? row.duration_ms : null,
                        toolCallCount: typeof row.tool_call_count === "number" ? row.tool_call_count : null,
                        retryable: typeof row.retryable === "number" ? row.retryable : null,
                        cancelledByUser: typeof row.cancelled_by_user === "number" ? row.cancelled_by_user : null,
                        contextExceeded: typeof row.context_exceeded === "number" ? row.context_exceeded : null,
                        errorType: typeof row.error_type === "string" ? row.error_type : null,
                        errorCode: typeof row.error_code === "string" ? row.error_code : null,
                      });
                      nativeTurnRowsBySession.set(sessionId, group);
                    }
                    // A failed turn persists only an aggregate error code, so the real
                    // reason is fetched from the per-request receipt of that same last
                    // turn, batched per page and guarded for older native schemas.
                    if (nativeTableNames.has("model_usage")) {
                      const modelColumns = new Set((nativeDb.prepare("pragma table_info(model_usage)").all() as Array<{ name?: string }>).map((column) => column.name));
                      if (modelColumns.has("session_id") && modelColumns.has("turn_id") && modelColumns.has("error_message")) {
                        const failedSessionIds = [...nativeTurnRowsBySession].filter(([, group]) =>
                          group.some((item) => item.turnId && ["error", "failed", "cancelled"].includes(item.status ?? ""))).map(([sessionId]) => sessionId);
                        if (failedSessionIds.length) {
                          const newestTurn = `order by started_at desc, ${turnColumns.has("completed_at") ? "completed_at" : "0+0"} desc, turn_id desc limit 1`;
                          const statement = nativeDb.prepare(`
                            select m.session_id as session_id, m.turn_id as turn_id,
                                   ${modelColumns.has("error_type") ? "cast(m.error_type as text) as error_type" : "null as error_type"},
                                   cast(m.error_message as text) as error_message
                            from model_usage m
                            where coalesce(m.error_message, '') <> ''
                              and (m.session_id, m.turn_id) in (
                                select value, (select turn_id from turn_usage where session_id = target.value ${newestTurn})
                                from json_each(?) as target
                              )
                            order by ${modelColumns.has("completed_at") ? "m.completed_at desc, m.rowid desc" : "m.rowid desc"}
                          `);
                          for (let offset = 0; offset < failedSessionIds.length; offset += 200) {
                            for (const row of statement.all(JSON.stringify(failedSessionIds.slice(offset, offset + 200))) as Array<Record<string, unknown>>) {
                              const sessionId = typeof row.session_id === "string" ? row.session_id : "";
                              const target = nativeTurnRowsBySession.get(sessionId)?.find((item) => item.turnId === row.turn_id);
                              if (!target) continue;
                              const message = safeNativeFailureField(row.error_message, 200);
                              const type = safeNativeFailureField(row.error_type, 96);
                              if (message) target.errorMessage = message;
                              if (type) target.modelErrorType = type;
                            }
                          }
                        }
                      }
                    }
                  }
                }
                const nativeLastInputBySession = new Map<string, number>();
                const nativePendingInputs = new Set<string>();
                let pendingInputsKnown = false;
                if (nativeTableNames.has("session_input")) {
                  const inputColumns = new Set((nativeDb.prepare("pragma table_info(session_input)").all() as Array<{ name?: string }>).map((column) => column.name));
                  pendingInputsKnown = inputColumns.has("session_id") && inputColumns.has("status");
                  if (inputColumns.has("session_id") && inputColumns.has("time_created")) {
                    const inputRows = nativeDb.prepare(`
                      select session_id, max(cast(time_created as integer)) as last_input_at
                      ${pendingInputsKnown ? ", max(case when status in ('promoted','cancelled','discarded') then 0 else 1 end) as pending" : ""}
                      from session_input where session_id in (select value from json_each(?)) group by session_id
                    `);
                    const taskIds = [...new Set(rows.map((task) => task.task_id))];
                    for (let offset = 0; offset < taskIds.length; offset += 200) {
                      for (const row of inputRows.all(JSON.stringify(taskIds.slice(offset, offset + 200))) as Array<{session_id: string; last_input_at?: number; pending?: number}>) {
                        if (typeof row.last_input_at === "number" && row.last_input_at > 0) nativeLastInputBySession.set(row.session_id, row.last_input_at);
                        if (row.pending === 1) nativePendingInputs.add(row.session_id);
                      }
                    }
                  } else pendingInputsKnown = false;
                }
                const messageColumns = nativeTableNames.has("message")
                  ? new Set((nativeDb.prepare("pragma table_info(message)").all() as Array<{ name?: string }>).map((column) => column.name)) : new Set();
                const canReadMessages = ["id", "session_id", "data", "sequence", "time_updated"].every((column) => messageColumns.has(column));
                // Hidden native reminders are provider context, not new admitted
                // conversation turns. Keep real and automation prompts intact.
                const conversationMessage = `not (case when json_valid(data) then
                  coalesce(json_extract(data, '$.synthetic'), 0) = 1
                  and coalesce(json_extract(data, '$.semantics.origin'), '') = 'agent_runtime'
                  and coalesce(json_extract(data, '$.semantics.kind'), '') in ('todo_reminder', 'system_reminder') else 0 end)`;
                const latestMessage = canReadMessages ? nativeDb.prepare(`select id, data, time_updated, sequence from message where session_id = ? and ${conversationMessage} order by sequence desc limit 1`) : undefined;
                const latestUser = canReadMessages ? nativeDb.prepare(`select id, data, sequence from message where session_id = ? and json_valid(data) and ${conversationMessage} and json_extract(data, '$.role') = 'user' order by sequence desc limit 1`) : undefined;
                for (const [sessionId, entry] of nativeSessions) {
                  const lastTurn = pickNativeLastTurn(nativeTurnRowsBySession.get(sessionId) ?? [], nativeLastInputBySession.get(sessionId));
                  if (!lastTurn) continue;
                  lastTurn.rootSession = entry.rootKnown && !entry.parentId;
                  if (pendingInputsKnown) lastTurn.pendingInput = nativePendingInputs.has(sessionId);
                  if ((lastTurn.status === "error" || lastTurn.status === "cancelled") && lastTurn.userMessageId && latestMessage && latestUser) {
                    try {
                      const user = latestUser.get(sessionId) as { id?: string; data?:string; sequence?: number } | undefined;
                      const tail = latestMessage.get(sessionId) as { id?: string; data?: string; time_updated?: number; sequence?: number } | undefined;
                      const info = tail?.data ? record(JSON.parse(tail.data)) : {};
                      const outcomeKnown = !!user?.id && !!tail?.id && typeof user.sequence === "number" && typeof tail.sequence === "number" && (info.role === "user" || info.role === "assistant");
                      if (outcomeKnown) {
                        lastTurn.userMessageMatchesLatest = user!.id === lastTurn.userMessageId;
                        lastTurn.sourceCommandId = nonEmptyString(record(record(user?.data?JSON.parse(user.data):{}).anchor).sourceCommandId);
                        const parentId = nonEmptyString(info.parentID);
                        const error = record(info.error);
                        lastTurn.assistantSucceeded = info.role === "assistant" && parentId === lastTurn.userMessageId
                          && !info.error && (info.finish === "stop" || info.finish === "length");
                        lastTurn.progressedAfterFailure = typeof tail?.time_updated !== "number" || typeof lastTurn.completedAt !== "number"
                          || tail.time_updated > lastTurn.completedAt
                          || (info.role === "assistant" && parentId !== lastTurn.userMessageId);
                        // turn_usage records terminal turns only. A newer desktop
                        // continuation can be doing tool work while this row still
                        // describes the old controller's cancellation.
                        if (info.role === "assistant" && parentId === user!.id && !info.error
                          && (!info.finish || info.finish === "tool-calls")
                          && typeof tail?.time_updated === "number"
                          && tail.time_updated > (lastTurn.completedAt ?? 0)) entry.ongoingAssistantAt = tail.time_updated;
                        const errorData = record(error.data);
                        // ZCode flags its own runtime shutdown as cancelled_by_user.
                        // Require the exact current failed assistant, not that flag
                        // or a stale error from an earlier user turn.
                        if (lastTurn.status === "cancelled" && lastTurn.cancelledByUser === true
                          && lastTurn.rootSession === true && lastTurn.pendingInput === false
                          && lastTurn.userMessageMatchesLatest === true && lastTurn.progressedAfterFailure === false
                          && info.role === "assistant" && parentId === lastTurn.userMessageId
                          && typeof tail?.time_updated === "number" && tail.time_updated >= (lastTurn.startedAt ?? Infinity)
                          && errorData.message === "ZCode Protocol runtime stopping"
                          && errorData.code === "model_request_failed" && errorData.turnResult === "cancelled"
                          && record(errorData.attribution).source === "runtime") lastTurn.transportLost = true;
                        const errorText = String(record(error.data).message ?? "");
                        lastTurn.requiresHuman = /captcha|verification required|authentication required/i.test(errorText);
                        if (lastTurn.requiresHuman) lastTurn.blockedReason = "Провайдер требует подтверждения в своём интерфейсе; автоматические повторы остановлены.";
                      }
                    } catch { /* Unknown/partial transcript never qualifies cold recovery. */ }
                  }
                  const proof = shutdownProofs.find(p => p.sessionId === sessionId && p.turnId === lastTurn.turnId);
                  if (ownedShutdownMatches(proof, lastTurn)) lastTurn.transportLost = true;
                  entry.lastTurn = lastTurn;
                }
              } else {
                nativeCanonicalizationError = "native_session_schema_missing";
              }
            } finally {
              if (nativeDb.isTransaction) nativeDb.exec("rollback");
              nativeDb.close();
            }
          } catch (error) {
            // The task index remains usable while the native transcript DB is
            // temporarily unavailable. Duplicate rows fall back to recency.
            nativeCanonicalizationError = `native_session_read_failed: ${error instanceof Error ? error.message : String(error)}`;
          }
        } else {
          nativeCanonicalizationError = "native_session_db_missing";
        }

        const rowsBySession = new Map<string, PersistedTaskRow[]>();
        for (const row of rows) {
          const group = rowsBySession.get(row.task_id) ?? [];
          group.push(row);
          rowsBySession.set(row.task_id, group);
        }
        const activeWindowMs = Number(process.env.AGENT_HERDER_ACTIVE_WINDOW_MS || 5 * 60 * 1_000);
        const requestedCwd = options.cwd ? resolve(options.cwd) : undefined;
        const sessions: AgentSession[] = [];
        for (const [sessionId, duplicateRows] of rowsBySession) {
          const native = nativeSessions.get(sessionId);
          const nativeDirectory = native?.directory ? resolve(native.directory) : undefined;
          const ranked = [...duplicateRows].sort((left, right) => {
            const leftPath = left.workspace_path ? resolve(left.workspace_path) : undefined;
            const rightPath = right.workspace_path ? resolve(right.workspace_path) : undefined;
            const leftIdentity = nonEmptyString(left.workspace_identity);
            const rightIdentity = nonEmptyString(right.workspace_identity);
            const leftScore = Number(Boolean(nativeDirectory && leftPath === nativeDirectory)) * 2
              + Number(Boolean(native?.workspaceIdentity && leftIdentity === native.workspaceIdentity));
            const rightScore = Number(Boolean(nativeDirectory && rightPath === nativeDirectory)) * 2
              + Number(Boolean(native?.workspaceIdentity && rightIdentity === native.workspaceIdentity));
            return rightScore - leftScore
              || Number(right.updated_at || right.created_at || 0) - Number(left.updated_at || left.created_at || 0)
              || right.task_rowid - left.task_rowid;
          });
          const row = ranked[0]!;
          const updatedAt = Number(row.updated_at || row.created_at || 0);
          const rawStatus = row.task_status?.toLowerCase();
          const nativeTimeUpdated = native?.timeUpdated;
          const observedLifecycle = lifecycleEntryFor("zcode", sessionId);
          let status: AgentSession["status"] = resolvePersistedZcodeStatus({
            rawStatus,
            tasksUpdatedAt: updatedAt,
            nativeUpdatedAt: nativeTimeUpdated,
            lifecycle: observedLifecycle,
            now: Date.now(),
            activeWindowMs,
          });
          // Recent assistant tool work is evidence of a newer continuation;
          // a terminal-only usage row and a completed task index are historical.
          if (status !== "needs_input" && zcodeStoredTailCanBeActive(rawStatus) && native?.ongoingAssistantAt
            && native.ongoingAssistantAt > (observedLifecycle?.at ?? 0)
            && native.ongoingAssistantAt <= Date.now()
            && Date.now() - native.ongoingAssistantAt < activeWindowMs) status = "running";
          const turn = native?.lastTurn ? { ...native.lastTurn } : undefined;
          // The task index can flatten a failed native turn to completed. Only
          // exact current transcript evidence may overlay that historical row;
          // a running lifecycle or pending human request always wins.
          if (status !== "running" && status !== "needs_input" && turn?.status === "error"
            && turn.cancelledByUser === false && turn.pendingInput === false
            && turn.userMessageMatchesLatest === true && turn.assistantSucceeded === false
            && turn.progressedAfterFailure === false && typeof turn.startedAt === "number"
            && typeof turn.completedAt === "number" && turn.startedAt <= turn.completedAt
            && turn.completedAt <= Date.now()) status = "error";
          const lastActivityMs = Math.max(updatedAt, nativeTimeUpdated ?? 0);
          const cwd = nativeDirectory || resolve(row.workspace_path || this.cwd);
          if (requestedCwd && cwd !== requestedCwd) continue;
          const workspaceIdentity = native?.workspaceIdentity || nonEmptyString(row.workspace_identity) || cwd;
          const workspaceKey = nonEmptyString(row.workspace_key) || cwd;
          // A detached SSH client can abort its ZCode process while the task
          // index still says this exact root task is running. ZCode records
          // that transport abort as cancelled_by_user=1, so the flag alone is
          // not human-stop proof. The durable HumanStopStore remains the
          // authority; mark this readonly tuple for cold same-ID recovery.
          if (turn?.status === "cancelled"
            && turn.cancelledByUser === true
            && rawStatus === "running"
            && workspaceIdentity.startsWith("remote:ssh:")
            && turn.rootSession === true
            && turn.pendingInput === false
            && turn.requiresHuman !== true) {
            turn.transportLost = true;
            if (status !== "needs_input") status = "error";
          }
          if (turn?.transportLost === true && status !== "needs_input") status = "error";
          this.persistedSessionIds.add(row.task_id);
          this.sessionWorkspaces.set(row.task_id, {
            workspacePath: cwd,
            workspaceIdentity,
            workspaceKey,
          });
          sessions.push({
            id: row.task_id,
            harness: "zcode" as const,
            status,
            title: row.title || "Untitled ZCode session",
            cwd,
            hostId: localSessionHostId(),
            lastActivity: timestamp(lastActivityMs),
            model: nonEmptyString(row.model),
            needsPermission: status === "needs_input",
            meta: {
              createdAt: typeof row.created_at === "number" && row.created_at > 0 ? new Date(row.created_at).toISOString() : undefined,
              persistedTaskStatus: rawStatus,
              discoverySource: "tasks-index",
              pinned: row.pinned === 1,
              workspaceIdentity,
              duplicateTaskRows: duplicateRows.length,
              ...(typeof nativeSessions.get(row.task_id)?.parentId === "string" ? {parentSessionId:nativeSessions.get(row.task_id)!.parentId} : {}),
              ...(nativeTimeUpdated ? { nativeTimeUpdated } : {}),
              ...(turn ? { nativeLastTurn: turn } : {}),
              ...(nativeTimeUpdated && nativeTimeUpdated > updatedAt ? { lastActivitySource: "native-session-db" } : {}),
              ...(duplicateRows.length > 1 ? {
                taskIndexWorkspacePaths: duplicateRows.map((candidate) => candidate.workspace_path).filter(Boolean),
              } : {}),
            },
          });
        }
        this.sessionSnapshotReceipt = {
          exhaustive: nativeCanonicalizationError === undefined,
          observedAt: new Date().toISOString(),
          source: "zcode-tasks-index",
          ...(nativeCanonicalizationError ? { reason: nativeCanonicalizationError } : {}),
        };
        return sessions.sort((left, right) => Date.parse(right.lastActivity) - Date.parse(left.lastActivity));
      } finally {
        db.close();
      }
    } catch (error) {
      this.sessionSnapshotReceipt = {
        exhaustive: false,
        observedAt: new Date().toISOString(),
        source: "zcode-tasks-index",
        reason: `tasks_index_read_failed: ${error instanceof Error ? error.message : String(error)}`,
      };
      console.error(`[agent-herder] ZCode tasks-index discovery failed: ${error instanceof Error ? error.message : String(error)}`);
      return [];
    }
  }

  async getSession(id: string): Promise<AgentSession | null> {
    if(this.officialRunning?.tasks.some(t=>t.sessionId===id)){
      const stored=await this.listPersistedSessions({});
      const observed=this.officialOverlay(stored).find(s=>s.id===id)??null;
      // running-tasks proves owner activity, not absence of a permission prompt.
      // Only the official existing-owner seam is safe for an on-demand read.
      if (observed && this.nativeReadWithoutActivation) {
        const snapshot = await this.readSnapshot(id, this.sessionWorkspaces.get(id)!);
        if (sessionInfoFromPayload(snapshot)?.sessionId !== id) throw new Error("Native session identity mismatch");
        const current = mapSession(snapshot, observed.cwd);
        const session={...observed, ...current, meta:{...observed.meta,...current.meta,activityObservedAt:new Date().toISOString(),activityExpiresAt:this.officialRunning.expiresAt,activityEvidence:'zcode-existing-native-snapshot'}};
        this.officialNativeStates.set(id,{session,expiresAt:Date.parse(this.officialRunning.expiresAt),pid:this.officialRunning.pid,generation:this.officialRunning.generation});
        return session;
      }
      return observed;
    }
    const lost=this.observedActiveTurns.get(id);
    if(lost?.workspaceCrash&&lost.workspaceRuntime&&workspaceCrashCurrent(this.localDbPath,id,lost.workspaceCrash,this.workspaceProcessProbe)){
      const session=lost.workspaceRuntime.session;
      return {...session,status:'error',meta:{...session.meta,nativeLoaded:false,nativeStatus:'error',activeTurnId:undefined,nativeActiveTurnId:undefined,
        nativeWorkspaceCrash:{turnId:lost.workspaceCrash.turnId,inputId:lost.workspaceCrash.inputId,at:lost.workspaceCrash.at}}};
    }
    for (const workspace of this.sessionWorkspaces.has(id) ? [this.sessionWorkspaces.get(id)!] : await this.workspaceCandidates()) {
      try {
        const snapshot = await this.readSnapshot(id, workspace);
        if (sessionInfoFromPayload(snapshot)?.sessionId !== id) throw new Error("Native session identity mismatch");
        let nativeEvents: Array<Record<string, unknown>> = [];
        let nativeEventHistoryAvailable = false;
        try {
          const eventSeq = snapshot.runtime?.eventSeq ?? 0;
          const afterSeq = Math.max(0, eventSeq - 200);
          nativeEvents = sessionEventsFromPayload(await this.callAgent("readSessionEvents", {
            ...workspace,
            sessionId: id,
            afterSeq,
            limit: 200,
          })).sort((left, right) => Number(left.seq ?? 0) - Number(right.seq ?? 0));
          const lastSeq = nativeEvents.length > 0 ? Number(nativeEvents.at(-1)?.seq) : 0;
          const firstSeq = nativeEvents.length > 0 ? Number(nativeEvents[0]?.seq) : 0;
          nativeEventHistoryAvailable = eventSeq === 0
            || (eventSeq <= 200 && lastSeq >= eventSeq && firstSeq <= 1);
        } catch {
          // Missing native event history is not proof that no human stop occurred.
        }
        this.sessionWorkspaces.set(id, workspace);
        const eventSeq = snapshot.runtime?.eventSeq ?? 0;
        this.sessionEventCursors.set(id, eventSeq);
        const mapped = mapSession(snapshot, workspace.workspacePath, undefined, nativeEvents, nativeEventHistoryAvailable);
        // Native renameTask persists the display title in its task metadata even
        // when an empty V4 snapshot still exposes the old draft title.
        const taskMetadata = await this.readTaskDisplayMetadata(id, workspace);
        if (taskMetadata?.title) mapped.title = taskMetadata.title;
        if (taskMetadata) mapped.meta = { ...mapped.meta, pinned: taskMetadata.pinned };
        const lastTurn = [...nativeEvents].reverse().find((event) =>
          (event.type === "turn.started" || event.type === "turn.completed" || event.type === "turn.failed") && nonEmptyString(event.turnId));
        const persisted = await this.readLocalTurnBoundary(id);
        const persistedInputId = nativeInputIdForTurn(snapshot, persisted?.turn);
        if (persisted?.turn && persistedInputId) persisted.turn = { ...persisted.turn, inputId: persistedInputId };
        const quotaFailure = persisted?.turn ? zcodeQuotaFailureFromSnapshot(id, snapshot, persisted.turn) : undefined;
        if (quotaFailure && persisted?.turn) {
          persisted.turn = { ...persisted.turn, inputId: quotaFailure.inputId, quotaFailure };
        }
        if (persisted?.turn?.status === 'cancelled' && (await getHumanStopStore().ownedZcodeShutdowns()).some(
          proof => proof.sessionId === id && proof.turnId === persisted.turn?.turnId)) {
          const cold = (await this.listPersistedSessions({cwd:workspace.workspacePath})).find(s => s.id === id);
          const exact = record(cold?.meta?.nativeLastTurn);
          if (exact.turnId === persisted.turn.turnId) persisted.turn = {...persisted.turn,...exact};
        }
        if (persisted?.turn?.transportLost === true && mapped.meta?.automationStop) {
          const stop = record(mapped.meta.automationStop);
          if (stop.turnId === persisted.turn.turnId) {
            await getHumanStopStore().ignoreNativeStop('zcode', id, stop as unknown as AutomationStopMarker);
            if (!await getHumanStopStore().isHeld('zcode', id)) delete mapped.meta.automationStop;
          }
        }
        if (persisted) mapped.meta = { ...mapped.meta, nativeLastTurn: persisted.turn, nativeHumanMessageCount: persisted.humanMessageCount };
        if (lastTurn && (!persisted?.turn || lastTurn.turnId !== persisted.turn.turnId)) mapped.meta = { ...mapped.meta, nativeLastTurn: {
          turnId: lastTurn.turnId,
          status: lastTurn.type === "turn.started" ? "inProgress" : lastTurn.type === "turn.failed" ? "failed" : "completed",
          completedAt: lastTurn.type === "turn.completed" && (typeof lastTurn.timestamp === "number" || typeof lastTurn.timestamp === "string") ? timestamp(lastTurn.timestamp) : undefined,
          kind: record(lastTurn.payload).executionKind || record(lastTurn.payload).kind,
        } };
        this.ensureSessionEventSubscription(id, workspace, eventSeq);
        mapped.meta = {...mapped.meta,nativeLoaded:true};
        return mapped;
      } catch {
        continue;
      }
    }
    // readSession is unavailable in headless spawns on current zcode-server
    // builds: it NPEs ("reading 'runtimePolicy'") for every interactive
    // session, params- and env-independent (the desktop-attached server
    // reads fine because the desktop app feeds it authority and cloud auth).
    // listSessions still returns those sessions — fall back to discovery.
    try {
      const sessions = await this.listSessions();
      const historical = sessions.find((session) => session.id === id);
      const identity=nonEmptyString(historical?.meta?.workspaceIdentity);
      if(historical?.cwd&&(!identity||identity===resolve(historical.cwd)))this.sessionWorkspaces.set(id,this.workspace(historical.cwd));
      return historical ? {...historical,meta:{...historical.meta,nativeLoaded:false}} : null;
    } catch {
      return null;
    }
  }

  /** The aggregate turn_usage row keeps only a placeholder code such as
   * UNKNOWN_ERROR, while the per-request receipt of the same turn names the real
   * reason a request ended. Absent table or columns stay a quiet omission. */
  private readTurnRequestFailure(db: NativeSqliteReader, sessionId: string, turnId: string | undefined,
    status: string | undefined): { modelErrorType?: string; errorMessage?: string } {
    if (!turnId || !["error", "failed", "cancelled"].includes(status ?? "")) return {};
    try {
      const columns = new Set((db.prepare("pragma table_info(model_usage)").all() as Array<{ name?: string }>).map((column) => column.name));
      if (!columns.has("turn_id") || !columns.has("error_message")) return {};
      const newest = columns.has("completed_at") ? "completed_at desc, rowid desc" : "rowid desc";
      const row = db.prepare(`select error_type, error_message from model_usage
        where session_id = ? and turn_id = ? and coalesce(error_message, '') <> ''
        order by ${newest} limit 1`).get(sessionId, turnId) as { error_type?: string; error_message?: string } | undefined;
      const message = safeNativeFailureField(row?.error_message, 200);
      const type = safeNativeFailureField(row?.error_type, 96);
      return { ...(type ? { modelErrorType: type } : {}), ...(message ? { errorMessage: message } : {}) };
    } catch { return {}; }
  }

  /** Exact indexed local receipt; live snapshots can omit turn-event history. */
  private async readLocalTurnBoundary(id: string): Promise<{ turn?: NativeLastTurn; humanMessageCount: number } | undefined> {
    if (!this.useLocalTurnMetadata || !existsSync(this.localDbPath)) return undefined;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(this.localDbPath, { readOnly: true });
      try {
        const row = db.prepare("select * from turn_usage where session_id = ? order by started_at desc, completed_at desc, turn_id desc limit 1").get(id) as Record<string, unknown> | undefined;
        const count = db.prepare(`select count(*) as n from message where session_id = ?
          and json_extract(data, '$.role') = 'user'
          and json_extract(data, '$.semantics.origin') = 'real_user'
          and json_extract(data, '$.semantics.kind') = 'user_prompt'
          and coalesce(json_extract(data, '$.synthetic'), 0) = 0
          and coalesce(json_extract(data, '$.visibility'), '') <> 'model-only'
          and coalesce(json_extract(data, '$.source'), '') = ''
          and coalesce(json_extract(data, '$.metadata.automationId'), '') = ''
          and coalesce(json_extract(data, '$.metadata.offPeakTaskId'), '') = ''
          and coalesce(json_extract(data, '$.metadata.inputId'), '') not like 'agent-herder:auto:%'`).get(id) as { n: number };
        const turn = row ? pickNativeLastTurn([{
          sessionId: id, turnId: nonEmptyString(row.turn_id), status: nonEmptyString(row.status),
          userMessageId: nonEmptyString(row.user_message_id),
          startedAt: typeof row.started_at === "number" ? row.started_at : undefined,
          completedAt: typeof row.completed_at === "number" ? row.completed_at : undefined,
          cancelledByUser: typeof row.cancelled_by_user === "number" ? row.cancelled_by_user : undefined,
          errorType: nonEmptyString(row.error_type),
          errorCode: nonEmptyString(row.error_code),
          ...this.readTurnRequestFailure(db, id, nonEmptyString(row.turn_id), nonEmptyString(row.status)),
        }]) : undefined;
        if (turn) {
          const inputsKnown = db.prepare("select name from sqlite_master where type = 'table' and name = 'session_input'").get();
          if (inputsKnown) {
            const pending = db.prepare("select 1 from session_input where session_id = ? and status not in ('promoted','cancelled','discarded') limit 1").get(id);
            turn.pendingInput = Boolean(pending);
          }
        }
        return { turn, humanMessageCount: count.n };
      } finally { db.close(); }
    } catch { return undefined; }
  }

  private async readTaskDisplayMetadata(id: string, workspace: ZcodeWorkspaceRef): Promise<{ title?: string; pinned: boolean } | undefined> {
    if (!this.tasksIndexDbPath || !existsSync(this.tasksIndexDbPath)) return undefined;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(this.tasksIndexDbPath, { readOnly: true });
      try {
        const columns = db.prepare("pragma table_info(tasks)").all() as Array<{ name: string }>;
        const pinnedColumn = columns.some((column) => column.name === "pinned") ? "pinned" : "0 as pinned";
        const rows = db.prepare(`select title, ${pinnedColumn} from tasks where task_id = ? and workspace_path = ? and workspace_identity = ? order by updated_at desc limit 2`)
          .all(id, workspace.workspacePath, workspace.workspaceIdentity) as Array<{ title?: string; pinned?: number }>;
        const titles = new Set(rows.map(row => nonEmptyString(row.title)).filter(Boolean));
        return rows.length ? { title: titles.size === 1 ? [...titles][0] : undefined, pinned: rows.every((row) => row.pinned === 1) } : undefined;
      } finally { db.close(); }
    } catch { return undefined; }
  }

  /** List projects from the app-server owner's native catalog. */
  async listProjects(): Promise<Array<{ id: string; name: string }>> {
    const tree = record(await this.client.call("project", "readTree", []));
    if (!Array.isArray(tree.projects)) throw new Error("ZCode native project catalog is unavailable or invalid");
    return tree.projects.map((value: unknown) => {
      const project = record(value);
      const id = nonEmptyString(project.id);
      if (!id) throw new Error("ZCode native project catalog contains a project without an ID");
      const roots = Array.isArray(project.roots) ? project.roots.map(record) : [];
      const name = nonEmptyString(project.name) || nonEmptyString(project.title) || nonEmptyString(roots[0]?.rootPath) || id;
      return { id, name };
    });
  }

  /** Resolve a project only from the current native owner catalog and an exact root match. */
  private async resolveNativeProjectId(workspacePath: string): Promise<string> {
    let tree: Record<string, unknown>;
    try {
      // Omitting hostId reads the app-server owner's catalog. Its ProjectRepository filters
      // rows to that native owner; do not substitute Agent Herder's host ID here.
      tree = record(await this.client.call("project", "readTree", []));
    } catch (error) {
      throw new Error(`ZCode native project mapping is unavailable: ${error instanceof Error ? error.message : String(error)}`);
    }
    if (!Array.isArray(tree.projects) || tree.projects.length === 0) {
      throw new Error("ZCode native project mapping has no registered projects for its owner namespace");
    }

    const projects = tree.projects.map(record);
    const nativeHosts = projects.map((project) => nonEmptyString(project.hostId));
    if (nativeHosts.some((hostId) => !hostId) || new Set(nativeHosts).size !== 1) {
      throw new Error("ZCode native project mapping has a missing or mixed owner host namespace");
    }

    const matches = projects.filter((project) => {
      const roots = Array.isArray(project.roots) ? project.roots.map(record) : [];
      const rootPath = nonEmptyString(roots[0]?.rootPath);
      const comparableRoot = rootPath && rootPath !== "/" ? rootPath.replace(/\/+$/, "") : rootPath;
      return roots.length === 1 && comparableRoot === workspacePath;
    });
    if (matches.length !== 1) {
      throw new Error(`ZCode native project mapping requires one registered project with exact root ${workspacePath}; found ${matches.length}`);
    }
    const projectId = nonEmptyString(matches[0]?.id);
    if (!projectId || nonEmptyString(matches[0]?.hostId) !== nativeHosts[0]) {
      throw new Error("ZCode native project mapping does not match its verified owner host namespace");
    }
    return projectId;
  }

  async createSession(options: CreateSessionOptions): Promise<AgentSession> {
    const requestsYolo = options.mode === "yolo" || options.mode === "fullAuto";
    if (options.fullAccess !== undefined && options.mode !== undefined
      && options.fullAccess !== requestsYolo) {
      throw new Error("Contradictory ZCode session permission options");
    }
    const workspace = this.workspace(options.cwd);
    const fullAccess = options.fullAccess ?? (options.mode === undefined || requestsYolo);
    const nativeProjectId = await this.resolveNativeProjectId(workspace.workspacePath);
    // The installed native bridge does not implicitly import user MCP config.
    // Read through its supported resolver before creating the runtime draft.
    const mcpServers = this.useLocalConfig
      ? configuredGptAdminMcp(await this.client.call("mcp-sync", "loadMcpFromUserDirectory", [{workspacePath: workspace.workspacePath}]), workspace.workspacePath)
      : [];
    const initialModel = options.model ? await this.resolveModelRef(options.model) : undefined;
    if (options.model && !initialModel) {
      throw new Error("ZCode model must be provider/model or a model ID with a known current provider");
    }
    const healthTools = options.name.startsWith("health_")
      ? { toolAllowlist: [...HEALTH_SESSION_TOOL_ALLOWLIST] }
      : {};
    let snapshot = await this.callAgent("createSession", {
      ...workspace,
      projectId: nativeProjectId,
      sessionTraceId: randomUUID(),
      // mode must be a concrete session mode ("build"): omitting it or
      // passing non-session values crashes this zcode-server build with an
      // NPE while resolving workspace defaults. Full-access creation is
      // confirmed separately through the native setMode response below.
      mode: fullAccess ? "yolo" : options.mode || "build",
      // Installed V4 persists a deferred draft before admitting its first input.
      // "immediate" skips that initialization and violates session_input's FK.
      persistence: "deferred",
      ...(mcpServers.length ? {mcpServers} : {}),
      ...(initialModel ? { model: initialModel } : {}),
      ...(initialModel?.options?.reasoningLevel ? { thoughtLevel: initialModel.options.reasoningLevel } : {}),
      ...healthTools,
    });
    const info = sessionInfoFromPayload(snapshot);
    if (!info) throw new Error("ZCode createSession returned no sessionId");
    if (fullAccess && nativePermissionMode(snapshot) !== "yolo") {
      snapshot = await this.callAgent("setMode", { ...workspace, sessionId: info.sessionId, mode: "yolo" });
      const updatedInfo = sessionInfoFromPayload(snapshot);
      if (updatedInfo?.sessionId !== info.sessionId || nativePermissionMode(snapshot) !== "yolo") {
        throw new Error("ZCode did not confirm full-access permission mode for the new session");
      }
    }
    this.sessionWorkspaces.set(info.sessionId, workspace);
    this.sessionEventCursors.set(info.sessionId, record(record(snapshot).runtime).eventSeq as number || 0);
    this.ensureSessionEventSubscription(info.sessionId, workspace, this.sessionEventCursors.get(info.sessionId));
    this.emitEvent({ kind: "session.created", harness: "zcode", sessionId: info.sessionId, status: "idle" });
    const created = mapSession(snapshot, workspace.workspacePath, undefined, [], true);
    if (!this.createdSessions.has(created.id)) {
      try {
        this.ownedDrafts.set(created.id, { proof: captureZcodeOwnedDraft(created.id, workspace, snapshot),
          generation: this.ownedDraftGeneration, pending: false });
      } catch {
        // Keep the confirmed creation receipt even when initial-input eligibility
        // is incomplete. An arbitrary resident session never supplies this proof.
      }
    }
    this.createdSessions.set(created.id, created);
    // A native draft has no task-index row before its first prompt. The supported
    // metadata command preserves its name without submitting a prompt. If that
    // command fails, retain the already-created address and truthful native title.
    try {
      await this.callTask("renameTask", { ...workspace, taskId: info.sessionId, title: options.name });
      this.desiredSessionTitles.set(info.sessionId, options.name);
      created.title = options.name;
      created.meta = { ...created.meta, titleRenameConfirmed: true };
    } catch {
      created.meta = { ...created.meta, titleRenameConfirmed: false, requestedTitle: options.name, metadataWarning: "title_rename_failed" };
    }
    return created;
  }

  async getParent(id: string): Promise<AgentSession | null> {
    const session = await this.getSession(id);
    const parentId = typeof session?.meta?.parentSessionId === "string" ? session.meta.parentSessionId : undefined;
    return parentId ? this.getSession(parentId) : null;
  }

  async listChildren(id: string): Promise<AgentSession[]> {
    const session = await this.getSession(id);
    if (!session) return [];
    const sessions = await this.listSessions({ cwd: session.cwd });
    return sessions.filter((candidate) => candidate.meta?.parentSessionId === id);
  }

  /** Read-only eligibility for the core's typed cold Queue decision. This
   * never substitutes persisted terminal error for a live idle observation. */
  get nativeColdContinuationSupported(): boolean {
    return this.nativeReadWithoutActivation && this.useLocalTurnMetadata
      && typeof this.client.callIfReady === "function" && typeof this.client.listen === "function";
  }

  async getQueuedContinuationState(id: string): Promise<AgentSession | null> {
    const session = await this.getSession(id);
    if (!session || !this.nativeColdContinuationSupported || session.meta?.nativeLoaded === true) return session;
    const unavailable = (): AgentSession => ({ ...session, meta: { ...session.meta, nativeStateObserved: false } });
    try {
      const before = readZcodeColdPreflight(this.localDbPath, id);
      const workspace = before.workspace;
      this.sessionWorkspaces.set(id, workspace);
      try {
        const current = await this.client.callIfReady!("zcode-agent", "readSession", [{ ...workspace, sessionId: id, runtimePolicy: "existing-only", messageLimit: 1 }]);
        if (sessionInfoFromPayload(current)?.sessionId !== id) return unavailable();
        return await this.getSession(id);
      } catch (error) {
        if (zcodeTranscriptFailure(error) !== "runtime_not_ready") return unavailable();
      }
      const held = await getHumanStopStore().isHeld("zcode", id);
      if (held) return { ...unavailable(), meta: { ...session.meta, nativeStateObserved: false, humanStop: true } };
      const fresh = readZcodeColdPreflight(this.localDbPath, id);
      assertZcodeColdPreflightUnchanged(before, fresh);
      return { ...session, meta: { ...session.meta, nativeStateObserved: false, nativeLoaded: false,
        nativeColdContinuation: { contract: ZCODE_COLD_CONTINUATION, sessionId: id,
          state: "cold_preparable", fingerprint: fresh.fingerprint, observedAtMs: Date.now() } } };
    } catch {
      return unavailable();
    }
  }

  /** Called only by the trusted AHAP Queue handoff. The Rust owner has already
   * durably entered handing_off and holds authority, HumanStop and quarantine
   * gates throughout this bounded operation. A V4 subscription is the native
   * residency lease; neither a transport connection nor a prior read is one. */
  async sendHerderQueuedMessage(id: string, options: SendMessageOptions): Promise<SendMessageResult> {
    const inputId = options.inputId;
    const refused = (reason: string): SendMessageResult => ({ ok: false, admitted: false,
      notSubmitted: true, nonRetryable: true, ...(inputId ? { inputId } : {}), error: reason });
    if (!this.nativeColdContinuationSupported || !options.queue || options.steer
      || !inputId || !inputId.trim() || /[\u0000-\u001f\u007f]/u.test(inputId)
      || options.durableUserDelivery || options.recoveryBoundary) {
      return refused("ZCode controlled Queue preparation is unavailable for this request.");
    }
    const ownedDraft = this.ownedDrafts.get(id);
    if (ownedDraft) {
      if (ownedDraft.firstInputId === undefined) {
        if (ownedDraft.generation !== this.ownedDraftGeneration) return refused("ZCode owned draft residency authority was lost.");
        const result = await this.sendOwnedDraftInitialInput(id, options, ownedDraft);
        ownedDraft.result = result;
        return result;
      }
      // Same-key observation preserves its original outcome, including UNKNOWN.
      // It never becomes permission to replay or a fabricated notSubmitted receipt.
      if (ownedDraft.firstInputId === inputId) return ownedDraft.result ?? {
        ok: false, inputId, admission: "unknown", admissionUnknown: true, nonRetryable: true,
        error: "ZCode owned draft initial attempt is already in progress.",
      };
      if (ownedDraft.pending) return refused("ZCode owned draft initial attempt was already consumed.");
    }
    let preparationAttempted = false;
    let lease: Awaited<ReturnType<typeof prepareZcodeContinuationSubscription>> | undefined;
    try {
      const stopStore = getHumanStopStore();
      if (await stopStore.isHeld("zcode", id)) return refused("ZCode session is explicitly stopped.");
      const before = readZcodeColdPreflight(this.localDbPath, id);
      const workspace = before.workspace;
      this.sessionWorkspaces.set(id, workspace);
      try {
        const current = await this.client.callIfReady!("zcode-agent", "readSession", [{ ...workspace, sessionId: id, runtimePolicy: "existing-only", messageLimit: 1 }]) as ZcodeSnapshot;
        if (sessionInfoFromPayload(current)?.sessionId !== id || current.session?.status !== "idle"
          || current.runtime?.activeTurnId || current.runtime?.activeTurnKind
          || !Array.isArray(current.runtime?.pendingRequestIds) || current.runtime.pendingRequestIds.length) {
          return refused("ZCode current native runtime does not permit idle Queue preparation.");
        }
      } catch (error) {
        if (zcodeTranscriptFailure(error) !== "runtime_not_ready") return refused("ZCode native runtime state is unverified.");
      }
      if (await stopStore.isHeld("zcode", id)) return refused("ZCode session is explicitly stopped.");
      assertZcodeColdPreflightUnchanged(before, readZcodeColdPreflight(this.localDbPath, id));
      // No await between the final persisted fence and the official lifecycle
      // boundary. This call can restore a cold session and is never a plain read.
      preparationAttempted = true;
      lease = await prepareZcodeContinuationSubscription(this.client, workspace, id);
      const current = await this.client.callIfReady!("zcode-agent", "readSession", [{ ...workspace, sessionId: id, runtimePolicy: "existing-only", messageLimit: 1 }]);
      assertZcodePreparedContinuation(before, current, lease.snapshot);
      assertZcodeColdPreflightUnchanged(before, readZcodeColdPreflight(this.localDbPath, id));
      if (await stopStore.isHeld("zcode", id)) throw new ZcodeColdContinuationError("native_human_stop");
      const queue = await lease.fresh();
      const finalRuntime = await this.client.callIfReady!("zcode-agent", "readSession", [{ ...workspace, sessionId: id, runtimePolicy: "existing-only", messageLimit: 1 }]);
      assertZcodePreparedContinuation(before, finalRuntime, queue);
      if (await stopStore.isHeld("zcode", id)) throw new ZcodeColdContinuationError("native_human_stop");
      assertZcodeColdPreflightUnchanged(before, readZcodeColdPreflight(this.localDbPath, id));
      const result = await this.sendMessage(id, options);
      if (result.ok !== true || result.notSubmitted === true) {
        return { ...result, notSubmitted: undefined, admission: "unknown", admissionUnknown: true, nonRetryable: true };
      }
      return result;
    } catch (error) {
      const code = error instanceof ZcodeColdContinuationError ? error.code : "native_preparation_unknown";
      return preparationAttempted
        ? { ok: false, inputId, admission: "unknown", admissionUnknown: true, nonRetryable: true,
          error: "ZCode Queue preparation crossed the lifecycle boundary: " + code }
        : refused("ZCode Queue preparation refused: " + code);
    } finally {
      await lease?.close();
    }
  }

  /** A newly created deferred draft has no SQLite row until native V4 admits its
   * first input. Only the creating instance can take this separate resident path. */
  private async sendOwnedDraftInitialInput(id: string, options: SendMessageOptions, entry: OwnedDraftEntry): Promise<SendMessageResult> {
    const inputId = options.inputId!;
    // Consume before any await or native boundary, including failed/unknown attempts.
    entry.firstInputId = inputId;
    entry.pending = true;
    let boundaryAttempted = false;
    let lease: Awaited<ReturnType<typeof openZcodeQueueSnapshot>> | undefined;
    const currentOwner = () => this.ownedDrafts.get(id) === entry && entry.pending && entry.generation === this.ownedDraftGeneration;
    const read = () => this.client.callIfReady!("zcode-agent", "readSession", [{
      ...entry.proof.workspace, sessionId: id, runtimePolicy: "existing-only", messageLimit: 1,
    }]);
    const refused = (code: string): SendMessageResult => ({ ok: false, admitted: false, inputId,
      notSubmitted: true, nonRetryable: true, error: "ZCode owned draft initial input refused: " + code });
    try {
      if (options.origin === "human") return refused("automation_origin_required");
      const stopStore = getHumanStopStore();
      if (await stopStore.isHeld("zcode", id)) return refused("native_human_stop");
      assertZcodeOwnedDraft(entry.proof, await read());
      if (await stopStore.isHeld("zcode", id)) return refused("native_human_stop");
      if (!currentOwner()) return refused("draft_owner_lost");
      // This is allowed only after the exact resident read above. Losing residency
      // is a refusal, never permission to restore a draft from the ownership cache.
      boundaryAttempted = true;
      lease = await openZcodeQueueSnapshot(this.client, entry.proof.workspace, id);
      assertZcodeOwnedDraft(entry.proof, await read(), lease.snapshot);
      const queue = await lease.fresh();
      assertZcodeOwnedDraft(entry.proof, await read(), queue);
      if (await stopStore.isHeld("zcode", id)) throw new Error("native_human_stop");
      if (!currentOwner()) throw new Error("draft_owner_lost");
      const result = normalizeSendAdmission(await this.sendConversationInput(id, options, { proof: entry.proof, currentOwner }));
      if (result.ok !== true || result.notSubmitted === true) {
        return { ...result, notSubmitted: undefined, admission: "unknown", admissionUnknown: true, nonRetryable: true };
      }
      return result;
    } catch (error) {
      const code = error instanceof ZcodeOwnedDraftError ? error.code : "draft_native_state_unverified";
      return boundaryAttempted
        ? { ok: false, inputId, admission: "unknown", admissionUnknown: true, nonRetryable: true,
          error: "ZCode owned draft initial input crossed the native boundary: " + code }
        : refused(code);
    } finally {
      entry.pending = false;
      await lease?.close();
    }
  }

  async sendMessage(id: string, options: SendMessageOptions & {workspaceCrashBoundary?:WorkspaceCrash}): Promise<SendMessageResult> {
    // The installed V4 writer can turn a requested queue admission into
    // startNow even after its read-only inputRouting says enqueue. A durable
    // user "After response" command must fail before any native write until
    // ZCode exposes an atomic deferred-only admission contract.
    if (options.queue && options.durableUserDelivery?.mode === "queue") {
      return { ok: false, admitted: false, notSubmitted: true, nonRetryable: true,
        ...(options.inputId ? { inputId: options.inputId } : {}),
        error: "ZCode не подтверждает отложенную очередь: команда «После ответа» не отправлена, чтобы не запустить её сразу." };
    }
    if (options.steer || options.queue || options.images?.length) {
      const result = normalizeSendAdmission(await this.sendConversationInput(id, options));
      const callerInputId = result.inputId ?? options.inputId;
      // A transport failure may follow a committed V4 input. Reconcile only
      // this command and session; never replay it or weaken a typed rejection.
      if (result.admissionUnknown && options.queue && !options.steer && options.inputId && options.inputId === callerInputId && this.useLocalTurnMetadata && existsSync(this.localDbPath)) {
        const origin = options.origin === "human" ? "human" : "automation";
        const command = zcodeInputId(callerInputId, origin);
        for (let attempt = 0; attempt < 20; attempt++) {
          const native = zcodeNativeAdmission(this.localDbPath, id, [command]);
          if ((native.state === "admitted" || native.state === "started") && native.userMessageId) {
            return { ok: true, admitted: true, inputId: callerInputId,
              nativeInputMessageId: native.userMessageId, ...(native.turnId ? {turnId:native.turnId} : {}) };
          }
          if (native.state === "failed") break;
          await new Promise(resolve => setTimeout(resolve, 100));
        }
      }
      if (callerInputId && (!result.inputId || !options.inputId || result.inputId === options.inputId)) {
        const origin = options.origin === "human" ? "human" : "automation";
        const native = zcodeNativeAdmission(this.localDbPath, id, [zcodeInputId(callerInputId, origin)]);
        // Only the native message row's exact sourceCommandId correlation is a
        // message receipt. A caller inputId or turnId alone is never promoted.
        if (native.state !== "unknown" && native.userMessageId) {
          return {
            ...result,
            nativeInputMessageId: native.userMessageId,
            ...(native.turnId ? { turnId: native.turnId } : {}),
          };
        }
      }
      return result;
    }
    const origin = options.origin === "human" ? "human" : "automation";
    const send = async (): Promise<{
      ok: boolean;
      error?: string;
      inputId?: string;
      baseline?: ZcodeSnapshot;
      acceptedStateRevision?: number;
    }> => {
      const baseline = await this.readCurrentSnapshot(id);
      const permissionError = this.pendingPermissionError(baseline);
      if (permissionError) return { ok: false, error: permissionError };
      const inputId = zcodeInputId(options.inputId || randomUUID(), origin);
      try {
        const stopStore = getHumanStopStore();
        if (await stopStore.isHeld("zcode", id)) return { ok: false, error: "Чат явно остановлен; автоматическая отправка запрещена." };
        if (origin !== "human") await stopStore.rememberGeneratedPrompt("zcode", id, options.message);
        if (await stopStore.isHeld("zcode", id)) return { ok: false, error: "Чат явно остановлен; автоматическая отправка запрещена." };
        const workspace = this.sessionWorkspaces.get(id) || this.workspace();
        const ack = record(await this.callAgent("sendPrompt", {
          ...workspace,
          sessionId: id,
          inputId,
          content: options.message,
        }));
        if (ack.accepted !== true) throw new Error("ZCode sendPrompt did not acknowledge prompt admission");
        const ackSessionId = nonEmptyString(ack.sessionId);
        if (ackSessionId && ackSessionId !== id) {
          throw new Error(`ZCode sendPrompt acknowledged a different session: ${ackSessionId}`);
        }
        const ackTurnId = nonEmptyString(ack.turnId) || nonEmptyString(record(ack.turn).id);
        if (origin !== "human" && ackTurnId) {
          try { await stopStore.rememberGeneratedPrompt("zcode", id, options.message, ackTurnId); }
          catch (error) { console.error(`[agent-herder] admitted ZCode prompt turn could not be registered: ${error instanceof Error ? error.message : String(error)}`); }
        }
        return {
          ok: true,
          inputId,
          baseline,
          acceptedStateRevision: typeof ack.stateRevision === "number" ? ack.stateRevision : undefined,
        };
      } catch (error) {
        return { ok: false, error: error instanceof Error ? error.message : String(error) };
      }
    };
    let result = await send();
    if (!result.ok) {
      if (options.queue && /prompt is already running/i.test(result.error ?? "")) {
        const queue = this.queuedPrompts.get(id) ?? [];
        if (!queue.some((item) => item.message === options.message && item.origin === origin)) queue.push({ message: options.message, origin });
        this.queuedPrompts.set(id, queue);
        this.scheduleQueuedPromptFlush(id);
        return { ok: true };
      }
      // Interactive TUI sessions between turns reject direct prompts ("Session
      // is not active"). Resuming re-attaches the session to this app-server,
      // after which the same prompt delivers.
      if (!isInactiveSessionError(result.error)) return result;
      const resumed = await this.resumeSession(id);
      if (!resumed.ok) {
        return isInactiveSessionError(resumed.error) ? terminalInactiveResult(id, resumed.error) : resumed;
      }
      result = await send();
      if (!result.ok) {
        return isInactiveSessionError(result.error) ? terminalInactiveResult(id, result.error) : result;
      }
    }

    const workspace = this.sessionWorkspaces.get(id) || this.workspace();
    this.sessionWorkspaces.set(id, workspace);
    const started = await this.waitForTurnStart(id, workspace, result.inputId!, options.message, result.baseline, result.acceptedStateRevision);
    if (!started.ok) {
      if (started.pending) {
        console.error(`[agent-herder] ZCode prompt accepted for ${id}, but native turn confirmation remains armed: ${started.error || "unknown error"}`);
        return { ok: true, admitted: true, pending: true };
      }
      const error = started.error || `ZCode native turn failed for ${id}`;
      console.error(`[agent-herder] ZCode prompt accepted for ${id}, and the native turn then failed: ${error}`);
      return { ok: false, admitted: true, nonRetryable: true, error };
    }
    await this.persistDesiredSessionTitle(id);
    // A source-command match in this exact session is the native user-message
    // receipt. Do not substitute the caller input ID or an unrelated turn ID.
    const native = zcodeNativeAdmission(this.localDbPath, id, [result.inputId!]);
    if (options.inputId && (native.state === "admitted" || native.state === "started") && native.userMessageId) {
      return { ok: true, admitted: true, inputId: options.inputId,
        nativeInputMessageId: native.userMessageId, ...(started.turnId ? { turnId: started.turnId } : {}) };
    }
    return { ok: true, ...(started.turnId ? { turnId: started.turnId } : {}) };
  }

  /** Native V4 owns start/guide/queue admission and command deduplication. Never
   * replace its receipt with our old RAM queue or retry through session/send. */
  private async sendConversationInput(id: string, options: SendMessageOptions & {workspaceCrashBoundary?:WorkspaceCrash}, ownedDraft?: { proof: ZcodeOwnedDraftProof; currentOwner: () => boolean }): Promise<SendMessageResult> {
    const origin = options.origin === "human" ? "human" : "automation";
    const inputId = options.inputId || randomUUID();
    const commandId = zcodeInputId(inputId, origin);
    const requestedDelivery: "guide" | "queue" = options.steer ? "guide" : "queue";
    let attempted = false;
    try {
      if (await getHumanStopStore().isHeld("zcode", id)) return {ok:false,inputId,error:"Чат явно остановлен; автоматическая отправка запрещена."};
      let baseline: ZcodeSnapshot;
      try {
        // Delivery must never use plain session/resume as an implicit
        // activation: that RPC carries no queue revision/IDs, so a zero-row
        // read cannot protect an accepted input arriving concurrently.
        baseline = await this.readConversationBaseline(id, false);
      } catch (error) {
        if (String(record(error).code) === "ZCODE_SESSION_LOAD_REQUIRES_CAS") {
          return { ok: false, inputId, admitted: false, notSubmitted: true, nonRetryable: true,
            error: error instanceof Error ? error.message : String(error) };
        }
        throw error;
      }
      if (ownedDraft) assertZcodeOwnedDraft(ownedDraft.proof, baseline);
      const permissionError = this.pendingPermissionError(baseline);
      if (permissionError) return { ok: false, inputId, error: permissionError };
      const stopStore = getHumanStopStore();
      if (await stopStore.isHeld("zcode", id)) return { ok: false, inputId, error: "Чат явно остановлен; автоматическая отправка запрещена." };
      if (origin !== "human") await stopStore.rememberGeneratedPrompt("zcode", id, options.message);
      if (await stopStore.isHeld("zcode", id)) return { ok: false, inputId, error: "Чат явно остановлен; автоматическая отправка запрещена." };
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      this.sessionWorkspaces.set(id,workspace);
      let recoverySnapshot = baseline;
      if (options.recoveryBoundary || options.workspaceCrashBoundary) {
        if (!this.client.callIfReady) return {ok:false,admitted:false,inputId,nonRetryable:true,error:'Проверка текущего native runtime недоступна; recovery не отправлено.'};
        recoverySnapshot = await this.client.callIfReady('zcode-agent', 'readSession', [{...workspace,sessionId:id,runtimePolicy:'existing-only',messageLimit:1}]) as ZcodeSnapshot;
        if (sessionInfoFromPayload(recoverySnapshot)?.sessionId !== id || recoverySnapshot.runtime?.activeTurnId
          || recoverySnapshot.runtime?.activeTurnKind || !Array.isArray(recoverySnapshot.runtime?.pendingRequestIds)
          || recoverySnapshot.runtime.pendingRequestIds.length) {
          return { ok: false, admitted: false, nonRetryable: true, inputId, error: 'В этой сессии появился новый ввод или работа; продолжение старого turn не отправлено.' };
        }
        // A Stop may be committed by another controller during the final read.
        // Finish all asynchronous holds before the synchronous native DB fence.
        if (await stopStore.isHeld('zcode',id)) return {ok:false,admitted:false,nonRetryable:true,inputId,error:'Чат явно остановлен; автоматическая отправка запрещена.'};
        if (options.recoveryBoundary&&!zcodeRecoveryBoundaryCurrent(this.localDbPath,id,options.recoveryBoundary)
          || options.workspaceCrashBoundary&&(this.getWorkspaceCrashBoundary(id)!==options.workspaceCrashBoundary
            || !workspaceCrashCurrent(this.localDbPath,id,options.workspaceCrashBoundary,this.workspaceProcessProbe))) return {ok:false,admitted:false,nonRetryable:true,inputId,error:'В этой сессии появился новый ввод или работа; продолжение старого turn не отправлено.'};
      }
      if (ownedDraft) {
        const fresh = await this.client.callIfReady!("zcode-agent", "readSession", [{
          ...ownedDraft.proof.workspace, sessionId: id, runtimePolicy: "existing-only", messageLimit: 1,
        }]);
        assertZcodeOwnedDraft(ownedDraft.proof, fresh);
        if (await stopStore.isHeld("zcode", id) || !ownedDraft.currentOwner()) {
          return { ok: false, inputId, admitted: false, notSubmitted: true, nonRetryable: true,
            error: "ZCode owned draft lost its initial-input authority." };
        }
      }
      attempted = true;
      // Pinned installed zcode-server.cjs exposes this exact service method.
      // Guide injects at the next supported native boundary; queue remains
      // a native input intent. Resuming processing is a separate user action.
      const params = {
        ...workspace,
        envelope: {
          commandId, clientId: "agent-herder", sessionId: id, type: "sendText",
          payload: { text: options.message, requestedDelivery, ...(options.images?.length ? { attachments: options.images.map((image) => ({ ref: image.path, fileName: image.fileName, mime: image.mimeType, bytes: image.bytes })) } : {}) }, issuedAt: Date.now(),
        },
      };
      // Guarded recovery never awaits a transport start/reconnect after the
      // synchronous native-input fence. sendText has no documented idle CAS.
      const ack = record(await (ownedDraft || options.recoveryBoundary || options.workspaceCrashBoundary
        ? this.client.callIfReady!('zcode-agent', 'sendConversationCommandV4', [params])
        : this.callAgent('sendConversationCommandV4', params)));
      if (ack.commandId !== commandId) throw new Error("ZCode вернул подтверждение другой команды; доставка не установлена.");
      const nativeInput = record(ack.result);
      if (ack.status !== "accepted" && ack.status !== "duplicate") {
        // Contradictory envelopes must not erase positive native input proof.
        if (nativeInput.type === "inputAccepted" && nonEmptyString(nativeInput.inputId)) {
          return { ok: false, admitted: true, admission: "accepted", inputId, nonRetryable: true,
            error: "Native вернул противоречивую квитанцию с принятым вводом; повтор запрещён." };
        }
        if (ack.status !== "rejected" || ack.admissionUnknown === true || ack.admitted === true || ack.pending === true
          || ack.admission === "accepted" || ack.admission === "pending" || ack.admission === "unknown"
          || Object.keys(nativeInput).length > 0) {
          return { ok: false, admitted: false, admissionUnknown: true, admission: "unknown", inputId, nonRetryable: true,
            error: "ZCode не подтвердил ни приём, ни точный отказ до отправки; повтор запрещён." };
        }
        return { ok: false, admitted: false, notSubmitted: true, admission: "not_submitted", inputId, nonRetryable: true,
          error: `ZCode не принял ${requestedDelivery === "guide" ? "доставку в текущий ход" : "сообщение в очередь"}: ${String(ack.reasonCode || ack.status || "invalid_receipt")}${ack.message ? ` (${String(ack.message)})` : ""}` };
      }
      if (nativeInput.type !== "inputAccepted" || !nonEmptyString(nativeInput.inputId)
        || !["guide", "queue", "startNow"].includes(String(nativeInput.delivery))) {
        throw new Error("ZCode подтвердил команду без подтверждения приёма сообщения; повторная отправка запрещена.");
      }
      if (requestedDelivery === "guide" && nativeInput.delivery === "queue") {
        // Native V4 stages a guide in its queue until a safe tool/model boundary.
        // Its persisted inputIntent then proves admittedDelivery=guide in the
        // original turn. ACK alone is pending, never failure or permission to replay.
        this.ensureSessionEventSubscription(id, workspace);
        return { ok: true, pending: true, inputId };
      }
      if (requestedDelivery === "queue" && nativeInput.delivery === "startNow" && !options.durableUserDelivery) {
        // A fresh ordinary input can be promoted immediately by V4. Only a
        // persisted exact source command makes this a usable message receipt.
        if (this.useLocalTurnMetadata && existsSync(this.localDbPath)) {
          for (let attempt = 0; attempt < 20; attempt++) {
            const native = zcodeNativeAdmission(this.localDbPath, id, [commandId]);
            if ((native.state === "admitted" || native.state === "started") && native.userMessageId) {
              return {ok:true, admitted:true, inputId, nativeInputMessageId:native.userMessageId,
                ...(native.turnId ? {turnId:native.turnId} : {})};
            }
            if (native.state === "failed") break;
            await new Promise(resolve => setTimeout(resolve, 100));
          }
        }
        return {ok:false, admitted:true, nonRetryable:true, inputId,
          error:"ZCode начал сообщение, но точный native receipt недоступен; повтор запрещён."};
      }
      if (nativeInput.delivery !== requestedDelivery) {
        return { ok: false, admitted: true, inputId, nonRetryable: true,
          error: `ZCode принял сообщение в другом режиме (${String(nativeInput.delivery)} вместо ${requestedDelivery}); повторная отправка запрещена.` };
      }
      if(origin==='automation'&&requestedDelivery==='queue'&&this.useLocalTurnMetadata){
        const current=this.observedActiveTurns.get(id)??{};
        const knownOwnInputs=current.knownOwnInputs??new Set<string>();
        if(knownOwnInputs.size<64)knownOwnInputs.add(commandId);
        this.observedActiveTurns.set(id,{...current,knownOwnInputs,...(current.workspaceCrash?{workspaceCrash:undefined,workspaceRuntime:undefined,turnId:undefined,inputId:undefined,hookStarted:false}:{})});
      }
      this.ensureSessionEventSubscription(id, workspace);
      // Admission is sufficient. Do not wait for a new turn: a guided input
      // belongs to the already active turn, and a queued input has not begun.
      return { ok: true, admitted: true, inputId, ...(nativeInput.delivery === "queue" ? { pending: true } : {}) };
    } catch (error) {
      return { ok: false, inputId, ...(attempted ? { admissionUnknown: true, nonRetryable: true } : {}),
        error: error instanceof Error ? error.message : String(error) };
    }
  }

  /**
   * A clean-idle start may bypass native queue admission only when the exact
   * native DB proves there is no older accepted input to overtake. Missing DB,
   * table, schema, or unreadable state is UNKNOWN and keeps the caller closed.
   */
  private async readPendingNativeInputs(sessionId: string): Promise<boolean | null> {
    if (!this.useLocalTurnMetadata || !existsSync(this.localDbPath)) return null;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(this.localDbPath, { readOnly: true });
      try {
        const table = db.prepare("select 1 from sqlite_master where type = 'table' and name = 'session_input'").get();
        if (!table) return null;
        const columns = new Set((db.prepare("pragma table_info(session_input)").all() as Array<{ name?: string }>).map((column) => column.name));
        if (!columns.has("session_id") || !columns.has("status")) return null;
        const pending = db.prepare("select 1 from session_input where session_id = ? and status not in ('promoted','cancelled','discarded') limit 1").get(sessionId);
        return Boolean(pending);
      } finally { db.close(); }
    } catch {
      return null;
    }
  }

  private async persistDesiredSessionTitle(id: string, attempt = 0): Promise<void> {
    const title = this.desiredSessionTitles.get(id);
    if (!title || !this.tasksIndexDbPath || !existsSync(this.tasksIndexDbPath)) return;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(this.tasksIndexDbPath);
      try {
        db.prepare("update tasks set title = ? where task_id = ?").run(title, id);
      } finally {
        db.close();
      }
    } catch (error) {
      console.error(`[agent-herder] ZCode title persistence failed for ${id}: ${error instanceof Error ? error.message : String(error)}`);
    }
    const delays = [250, 1_000, 3_000, 10_000, 30_000];
    if (attempt >= delays.length) {
      this.desiredSessionTitles.delete(id);
      this.titlePersistenceTimers.delete(id);
      return;
    }
    const previous = this.titlePersistenceTimers.get(id);
    if (previous) clearTimeout(previous);
    const timer = setTimeout(() => {
      this.titlePersistenceTimers.delete(id);
      void this.persistDesiredSessionTitle(id, attempt + 1);
    }, delays[attempt]!);
    timer.unref?.();
    this.titlePersistenceTimers.set(id, timer);
  }

  async setSessionPinned(id: string, pinned: boolean): Promise<ControlResult> {
    if (!this.tasksIndexDbPath || !existsSync(this.tasksIndexDbPath)) {
      return { ok: false, error: "ZCode tasks index is unavailable" };
    }
    const delays = [0, 50, 100, 250, 500, 1_000, 2_000];
    let lastError = `ZCode session ${id} is missing from the tasks index`;
    for (const delayMs of delays) {
      if (delayMs > 0) await new Promise((resolve) => setTimeout(resolve, delayMs));
      try {
        const { DatabaseSync } = await import("node:sqlite");
        const db = new DatabaseSync(this.tasksIndexDbPath);
        try {
          db.exec("pragma busy_timeout=5000");
          const columns = db.prepare("pragma table_info(tasks)").all() as Array<{ name?: string }>;
          if (!columns.some((column) => column.name === "pinned")) {
            return { ok: false, error: "ZCode tasks index does not expose pinned" };
          }
          const changed = db.prepare("update tasks set pinned = ? where task_id = ? and coalesce(deleted, 0) = 0").run(pinned ? 1 : 0, id);
          if (Number(changed.changes) > 0) {
            const created = this.createdSessions.get(id);
            if (created) created.meta = { ...created.meta, pinned };
            return { ok: true, sessionId: id };
          }
        } finally {
          db.close();
        }
      } catch (error) {
        lastError = error instanceof Error ? error.message : String(error);
      }
    }
    return { ok: false, error: lastError };
  }

  /** Official task-shell archive preserves native session history. */
  async archiveSession(id: string): Promise<ControlResult> {
    if (!id.trim() || id.length > 4096 || /[\u0000-\u001f\u007f]/u.test(id)) {
      return { ok: false, error: "ZCode archive requires an exact session id" };
    }
    const workspace = this.sessionWorkspaces.get(id) || this.workspace();
    // Task-shell archive must also work after the agent runtime stopped.
    // The official archiveTask transaction looks up this exact workspace/task
    // key and refuses missing/deleted rows before writing; readSession would
    // incorrectly require an active model runtime for this index operation.
    // zcode-task.archiveTask commits archived=true in the official tasks index
    // and returns task metadata. Metadata has no archived flag, so confirm
    // membership via the same service's archived list rather than invent one.
    const archived = record(await this.callTask("archiveTask", { ...workspace, taskId: id }));
    const matches = (task: Record<string, unknown>) => task.taskId === id
      && task.workspacePath === workspace.workspacePath
      && (!task.workspaceIdentity || task.workspaceIdentity === workspace.workspaceIdentity);
    if (!matches(archived)) throw new Error("ZCode archive acknowledgement identity mismatch; outcome unknown");
    const list = await this.callTask("listArchivedTasks", workspace);
    if (!Array.isArray(list) || !list.some(task => matches(record(task)))) {
      throw new Error("ZCode archive not confirmed by native archived list; outcome unknown");
    }
    this.createdSessions.delete(id);
    return { ok: true, sessionId: id };
  }

  async stopSession(id: string): Promise<ControlResult> {
    return this.stopGeneration(id);
  }

  async cancelTurn(id: string): Promise<ControlResult> {
    return this.stopGeneration(id);
  }

  private async stopGeneration(id: string): Promise<ControlResult> {
    const before = await this.readCurrentSnapshot(id).catch(() => undefined);
    const turnId = nonEmptyString(record(record(before).runtime).activeTurnId);
    this.locallyCancelledSessions.set(id, { requestedAt: Date.now(), ...(turnId ? { turnId } : {}) });
    try {
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      await this.callTask("stopGeneration", { ...workspace, taskId: id });
      return { ok: true };
    } catch (error) {
      this.locallyCancelledSessions.delete(id);
      const message = error instanceof Error ? error.message : String(error);
      if (/timed out/i.test(message)) {
        // A provider request can wedge the single ZCode app-server so even
        // stopGeneration cannot be served. Recycle only this adapter-owned
        // child before the caller starts the approved fallback provider.
        await this.dispose();
        try { await this.init(); } catch { /* the next explicit request will retry init */ }
      }
      return { ok: false, error: message };
    }
  }

  async detach(_id: string): Promise<ControlResult> {
    return { ok: true };
  }

  async terminate(id: string): Promise<ControlResult> {
    try {
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      await this.callAgent("closeSession", { ...workspace, sessionId: id });
      return { ok: true };
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  async recover(id: string, message?: string): Promise<ControlResult> {
    const resumed = await this.resumeSession(id);
    if (!resumed.ok || !message) return resumed;
    return this.sendMessage(id, { message, queue: true });
  }

  async getCoordinationActiveTurnId(id:string):Promise<string|null>{
    const workspace=this.sessionWorkspaces.get(id);if(!workspace||!this.client.callIfReady)return null;
    const snapshot=await this.client.callIfReady('zcode-agent','readSession',[{...workspace,sessionId:id,runtimePolicy:'existing-only',messageLimit:1}]) as ZcodeSnapshot;
    if(sessionInfoFromPayload(snapshot)?.sessionId!==id||sessionInfoFromPayload(snapshot)?.status!=='running'
      ||this.pendingPermissionError(snapshot)||!Array.isArray(snapshot.runtime?.pendingRequestIds)||snapshot.runtime.pendingRequestIds.length)return null;
    return nonEmptyString(snapshot.runtime?.activeTurnId)||null;
  }
  async sendActiveMessage(id:string,options:SendMessageOptions):Promise<ControlResult>{return reserveCurrentTurnContext(this,id,options);}
  async getCoordinationMessageAdmission(id:string,inputId:string){return currentTurnContextReceipt(this,id,inputId);}

  async getMessageAdmission(id: string, inputId: string, cwd?: string): Promise<MessageAdmissionResult> {
    const workspace = this.sessionWorkspaces.get(id) || this.workspace(cwd);
    const read = async () => sessionEventsFromPayload(await this.callAgent("readSessionEvents", {
      ...workspace,
      sessionId: id,
      limit: 200,
    }));
    let events: Array<Record<string, unknown>> = [];
    let eventReadError: string | undefined;
    try {
      events = await read();
    } catch (error) {
      eventReadError = error instanceof Error ? error.message : String(error);
      if (isInactiveSessionError(error)) {
        const resumed = await this.resumeSession(id);
        if (!resumed.ok) return { state: "unknown", error: resumed.error || "native resume failed during admission reconciliation" };
        try { events = await read(); }
        catch (retryError) { eventReadError = retryError instanceof Error ? retryError.message : String(retryError); }
      }
    }
    const identities = new Set([inputId, zcodeInputId(inputId, "automation")]);
    const matches = (value: unknown) => typeof value === "string" && identities.has(value);
    const addIdentity = (value: unknown) => { const id = nonEmptyString(value); if (id) identities.add(id); };
    const inputs = (payload: Record<string, unknown>) => [payload, ...(Array.isArray(payload.drainedInputs) ? payload.drainedInputs.map(record) : [])];
    const belongs = (input: Record<string, unknown>) => [input.inputId, input.pendingInputId, input.sourceCommandId, record(input.intent).sourceCommandId].some(matches);
    // First recover canonical command-to-native input attribution; strict
    // turn.failed carries only native inputId, and history order can vary.
    for (const event of events) {
      for (const input of inputs(record(event.payload))) {
        if (!belongs(input)) continue;
        addIdentity(input.inputId); addIdentity(input.pendingInputId);
      }
    }
    let messageAdmitted = false;
    let messageReadError: string | undefined;
    try {
      let messages: ZcodeMessage[];
      try { messages = snapshotMessages(await this.callAgent("readSessionMessages", { ...workspace, sessionId: id, limit: 200 })); }
      catch { messages = snapshotMessages(await this.readSnapshot(id, workspace)); }
      for (const message of messages) {
        const info = record(message.info);
        const metadata = record(info.metadata);
        if (info.role !== "user" || ![info.sourceCommandId, record(info.anchor).sourceCommandId, metadata.sourceCommandId, metadata.inputId, record(metadata.inputIntent).sourceCommandId, record(metadata.conversationInputIntent).sourceCommandId].some(matches)) continue;
        messageAdmitted = true;
        addIdentity(metadata.inputId);
      }
    } catch (error) {
      messageReadError = error instanceof Error ? error.message : String(error);
    }
    let admitted = messageAdmitted;
    for (const event of events) {
      if (!inputs(record(event.payload)).some(belongs)) continue;
      const type = nonEmptyString(event.type);
      if (type === "turn.failed") return { state: "failed", error: admittedNativeTurnFailure(id, event) };
      if (["turn.completed", "turn.started", "turn.steerQueued", "turn.steerDrained"].includes(type || "")) admitted = true;
    }
    if (this.useLocalTurnMetadata && (!admitted || eventReadError)) {
      const native=zcodeNativeAdmission(this.localDbPath,id,[...identities]);
      if(native.state==='failed')return {state:'failed',error:'Точный принятый native turn завершился ошибкой или отменой; повторная отправка запрещена.'};
      admitted=admitted||native.state!=='unknown';
    }
    return admitted ? { state: "admitted" } : { state: "unknown", error: messageReadError || eventReadError || "В доступной истории ZCode нет подтверждения этого сообщения; повторная отправка запрещена." };
  }

  async forkSession(_id: string, _message?: string): Promise<ControlResult> {
    return unsupported("fork");
  }

  async respondPermission(
    sessionId: string,
    permissionId: string,
    response: "allow" | "deny",
    remember = false,
  ): Promise<{ ok: boolean; error?: string }> {
    try {
      const workspace = this.sessionWorkspaces.get(sessionId) || this.workspace();
      await this.callTask("respondPermission", {
        ...workspace,
        taskId: sessionId,
        requestId: permissionId,
        optionId: response === "deny" ? "deny" : remember ? "allowAlways" : "allowOnce",
      });
      return { ok: true };
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  async getPermissionState(sessionId: string): Promise<HarnessPermissionState | null> {
    try {
      const workspace = this.sessionWorkspaces.get(sessionId) || this.workspace();
      const snapshot = await this.readSnapshot(sessionId, workspace, 1);
      if (sessionInfoFromPayload(snapshot)?.sessionId !== sessionId) return null;
      const projection = record(record(snapshot).projection);
      const pending = Array.isArray(projection.pendingPermissions) ? projection.pendingPermissions.map(record) : [];
      const ids = Array.isArray(snapshot.runtime?.pendingRequestIds) ? snapshot.runtime.pendingRequestIds.map(String) : [];
      return {
        target: { hostId: localSessionHostId(), harness: "zcode", sessionId },
        ...(nativePermissionMode(snapshot) ? { currentMode: nativePermissionMode(snapshot) } : {}),
        scope: "session",
        supportedModes: ["yolo"],
        canSetMode: true,
        pendingRequests: ids.map((id) => {
          const request = pending.find((candidate) => String(candidate.requestId) === id);
          return {
            id,
            ...(request && nonEmptyString(request.turnId) ? { turnId: nonEmptyString(request.turnId) } : {}),
            ...(request && nonEmptyString(request.toolName) ? { toolName: nonEmptyString(request.toolName) } : {}),
            ...(request && nonEmptyString(request.command) ? { command: nonEmptyString(request.command) } : {}),
            ...(request && nonEmptyString(request.reason) ? { reason: nonEmptyString(request.reason) } : {}),
            canRespond: true,
            nativeMethod: "zcode-agent.respondPermission",
          };
        }),
        observedAt: new Date().toISOString(),
      };
    } catch {
      return null;
    }
  }

  async setPermissions(sessionId: string, options: SetPermissionsOptions): Promise<{ ok: boolean; error?: string }> {
    if (options.allowedTools) return { ok: false, error: "ZCode exposes native mode switching, not per-tool permission rules" };
    const requested = options.mode;
    if (!requested) return { ok: false, error: "A native permission mode is required" };
    const mode = requested === "fullAuto" || requested === "yolo" ? "yolo" : undefined;
    if (!mode) return { ok: false, error: `Unsupported ZCode permission mode: ${requested}` };
    try {
      const workspace = this.sessionWorkspaces.get(sessionId) || this.workspace();
      const before = await this.readSnapshot(sessionId, workspace, 1);
      if (sessionInfoFromPayload(before)?.sessionId !== sessionId) return { ok: false, error: "Native session identity mismatch" };
      if (before.runtime?.pendingRequestIds?.length) return { ok: false, error: "A native permission request is pending; resolve that exact request separately before changing mode" };
      const result = await this.callAgent("setMode", { ...workspace, sessionId, mode });
      if (sessionInfoFromPayload(result)?.sessionId !== sessionId || nativePermissionMode(result) !== mode) {
        return { ok: false, error: "ZCode did not confirm the requested permission mode for this session" };
      }
      const readback = await this.readSnapshot(sessionId, workspace, 1);
      if (sessionInfoFromPayload(readback)?.sessionId !== sessionId || nativePermissionMode(readback) !== mode) {
        return { ok: false, error: "ZCode permission mode readback did not match the request" };
      }
      return { ok: true };
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  private readonly compactingSessions = new Map<string, { inputId: string; turnId?: string; expiresAt: number }>();

  async compactSession(id: string, options: CompactSessionOptions): Promise<ControlResult> {
    let attempted = false;
    if (!this.initialized) return { ok: false, error: "ZCode ещё не подключён; холодная сессия не загружается ради компакта." };
    try {
      if (await getHumanStopStore().isHeld("zcode", id)) return { ok: false, error: "Сессия явно остановлена; автокомпакт запрещён." };
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      const snapshot = await this.readSnapshot(id, workspace);
      if (sessionInfoFromPayload(snapshot)?.sessionId !== id) return { ok: false, error: "Native session identity mismatch" };
      if (snapshot.runtime?.activeTurnId || snapshot.runtime?.activeTurnKind || snapshot.runtime?.pendingRequestIds?.length
        || !["idle", "stopped", "completed"].includes(String(snapshot.session?.status))) return { ok: false, error: "Сессия работает или ждёт человека; компакт отложен." };
      if (!Number.isSafeInteger(snapshot.runtime?.stateRevision)) return { ok: false, error: "Нативная ревизия контекста неизвестна; компакт отложен." };
      const prompt = latestExplicitUserPrompt(snapshot.messages || [], []);
      if (options.expectedUserMessageId && prompt?.id !== options.expectedUserMessageId) return { ok: false, error: "Появилось новое сообщение; компакт отложен." };
      if (await getHumanStopStore().isHeld("zcode", id)) return { ok: false, error: "Сессия явно остановлена; автокомпакт запрещён." };
      attempted = true;
      this.compactingSessions.set(id, { inputId: options.inputId, expiresAt: Date.now() + 15 * 60_000 });
      const result = record(await this.callAgent("compactSession", {
        ...workspace, sessionId: id, inputId: options.inputId, expectedRevision: snapshot.runtime?.stateRevision,
        instructions: "Сохрани исходную цель, решения, выполненные действия, важные файлы, проверки и оставшуюся работу. Не выполняй задачу и не повторяй внешние действия.",
      }));
      const compact = record(result.compact);
      const returned = sessionInfoFromPayload(result.snapshot);
      if (returned?.sessionId !== id) return { ok: false, admissionUnknown: true, nonRetryable: true, inputId: options.inputId, error: "Компакт не подтвердил исходный session ID; повтор запрещён." };
      if (compact.state === "already_running") { this.compactingSessions.delete(id); return { ok: false, nonRetryable: true, error: "В этой сессии уже выполняется компакт." }; }
      if (compact.state === "accepted" && compact.inputId !== undefined && compact.inputId !== options.inputId) return { ok: false, admissionUnknown: true, nonRetryable: true, error: "Подтверждён другой compact input ID; повтор запрещён." };
      this.ensureSessionEventSubscription(id, workspace);
      return { ok: true, admitted: true, inputId: options.inputId, sessionId: id, pending: compact.state === "accepted" };
    } catch (error) {
      this.compactingSessions.delete(id);
      return { ok: false, admissionUnknown: attempted, nonRetryable: attempted, inputId: options.inputId, error: error instanceof Error ? error.message : String(error) };
    }
  }

  async changeModel(sessionId: string, model: string): Promise<{ ok: boolean; error?: string }> {
    try {
      const workspace = this.sessionWorkspaces.get(sessionId) || this.workspace();
      const snapshot = await this.readConversationBaseline(sessionId);
      const current = record(record(snapshot).settings).model;
      const currentModel = record(current).current as ZcodeModelRef | undefined;
      const modelRef = await this.resolveModelRef(model, currentModel?.providerId);
      if (!modelRef?.providerId || !modelRef.modelId) {
        return { ok: false, error: "ZCode model must be provider/model or a model ID with a known current provider" };
      }
      if (!modelRef.options?.reasoningLevel) {
        const findOption = (state: unknown) => {
          const available = record(record(record(state).settings).model).available;
          return (Array.isArray(available) ? available : []).map(record).find(option => {
            const ref = record(option.ref);
            return ref.providerId === modelRef.providerId && ref.modelId === modelRef.modelId && Boolean(nonEmptyString(record(option.reasoning).defaultLevel));
          });
        };
        // A session snapshot may expose only its current model. The native
        // provider registry advertises the valid reasoning levels for new models.
        const entry = findOption(snapshot);
        const catalog = entry ? undefined : await this.readNativeModelCatalog(workspace);
        const available = record(record(catalog?.settings).model).available;
        const registryEntry = (Array.isArray(available) ? available : []).map(record).find(option => {
          const ref = record(option.ref); return ref.providerId === modelRef.providerId && ref.modelId === modelRef.modelId;
        });
        const reasoning = record((entry ?? registryEntry)?.reasoning);
        const levels = Array.isArray(reasoning.levels) ? reasoning.levels.map(record).map(level => nonEmptyString(level.value)).filter(Boolean) : [];
        const currentLevel = currentModel?.options?.reasoningLevel;
        const defaultLevel = nonEmptyString(reasoning.defaultLevel)
          || (currentLevel && levels.includes(currentLevel) ? currentLevel : undefined)
          || (levels.length === 1 ? levels[0] : undefined);
        if (defaultLevel) modelRef.options = { reasoningLevel: defaultLevel };
        else if (levels.length) return { ok: false, error: "Для этой модели выберите уровень мышления в списке моделей." };
      }
      await this.callAgent("setModel", { ...workspace, sessionId, model: modelRef });
      return { ok: true };
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  async getTranscript(id: string): Promise<string | null> {
    const messages = await this.getSessionMessages(id, 200);
    if (!messages || messages.length === 0) return null;
    return messages
      .map((message) => `${message.role}: ${message.text || message.parts.map((part) => part.text || part.output || "").join(" ")}`)
      .join("\n\n");
  }

  async getRawTranscript(id: string): Promise<RawTranscriptExport | null> {
    try {
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      // Never substitute a bounded current-state snapshot for full history.
      const snapshot = await this.callAgent("readSession", {
        ...workspace, runtimePolicy: "existing-only", sessionId: id,
      }) as ZcodeSnapshot;
      if (snapshot?.session?.sessionId !== id || !Array.isArray(snapshot.messages)) {
        throw new ZcodeNativeTranscriptError("native_identity_mismatch");
      }
      return {
        bytes: Buffer.from(JSON.stringify(snapshot, null, 2), "utf8"),
        complete: true,
        source: { kind: "native-api", location: "zcode app-server session/read", format: "json" },
        timestampCoverage: "native",
      };
    } catch (nativeError) {
      let persisted: ZcodeTranscriptFailureCode = "native_source_disabled";
      // An injected client never gains ambient native DB access. A configured
      // local store is already the adapter's canonical message-history seam.
      if (this.allowLocalSessionHistory) {
        try { return await readZcodeNativeTranscript(this.localDbPath, id); }
        catch (error) { persisted = zcodeTranscriptFailure(error); }
      }
      throw new ZcodeTranscriptReadError({
        source: "zcode-native-transcript", native: zcodeTranscriptFailure(nativeError), persisted,
      });
    }
  }

  async getSessionMessages(id: string, limit = 100): Promise<SessionMessageView[] | null> {
    if (this.persistedSessionIds.has(id)) {
      const local = await this.readLocalSessionMessages(id, limit);
      if (local?.length || !this.isReady()) return local;
    }
    try {
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      const result = await this.callAgent("readSessionMessages", {
        ...workspace,
        sessionId: id,
        limit,
      });
      const messages = snapshotMessages(result).map(mapMessage);
      if (messages.length > 0) return messages;
    } catch {
      // Current headless zcode-server builds can list interactive sessions but
      // fail readSession/readSessionMessages because desktop runtimePolicy is
      // absent. The CLI SQLite store remains the canonical local transcript.
    }
    return this.readLocalSessionMessages(id, limit);
  }

  async getSessionMessagesPage(id: string, limit = 100): Promise<SessionMessageHistoryPage | null> {
    return this.readLocalSessionMessagePage(id, limit);
  }

  async getFirstUserMessage(id: string): Promise<SessionMessageView | null> {
    if (this.useLocalConfig) {
      const local = await this.readLocalFirstUserMessage(id);
      if (local || !this.isReady()) return local;
    }
    try {
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      const snapshot = await this.readSnapshot(id, workspace);
      const firstUser = (snapshot.messages ?? []).map(mapMessage).find((message) => message.role === "user");
      if (firstUser) return firstUser;
    } catch {
      // Fall through to the canonical local store when the headless runtime
      // cannot expose a desktop-created session.
    }
    return this.readLocalFirstUserMessage(id);
  }

  private async readLocalFirstUserMessage(id: string): Promise<SessionMessageView | null> {
    if (!this.useLocalConfig || !existsSync(this.localDbPath)) return null;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(this.localDbPath, { readOnly: true });
      try {
        const row = db.prepare(`
          select id, data
          from message indexed by message_session_sequence_idx
          where session_id = ? and json_extract(data, '$.role') = 'user'
          order by sequence, time_created, id
          limit 1
        `).get(id) as { id: string; data: string } | undefined;
        if (!row) return null;
        const data = JSON.parse(row.data) as Record<string, unknown>;
        const parts = db.prepare(`
          select data
          from part
          where session_id = ? and message_id = ?
          order by sequence, time_created, id
        `).all(id, row.id) as Array<{ data: string }>;
        return mapMessage({
          info: { ...data, messageId: row.id } as ZcodeMessage["info"],
          parts: parts.map((part) => JSON.parse(part.data) as Record<string, unknown>),
        }, 0);
      } finally {
        db.close();
      }
    } catch {
      return null;
    }
  }

  private async readLocalSessionMessages(id: string, limit: number): Promise<SessionMessageView[] | null> {
    return (await this.readLocalSessionMessagePage(id, limit))?.messages ?? null;
  }

  private async readLocalSessionMessagePage(id: string, limit: number): Promise<SessionMessageHistoryPage | null> {
    if (!this.allowLocalSessionHistory || !existsSync(this.localDbPath)) return null;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(this.localDbPath, { readOnly: true });
      let transactionOpen = false;
      try {
        db.exec("PRAGMA query_only=ON; PRAGMA busy_timeout=1000; BEGIN");
        transactionOpen = true;
        const bounded = Math.max(1, Math.min(Number.isFinite(limit) ? Math.floor(limit) : 100, 200));
        const sessionRow = db.prepare("select id from session where id = ?").get(id) as { id?: string } | undefined;
        if (!sessionRow || sessionRow.id !== id) return null;
        const rows = db.prepare(`
          select id, data
          from message indexed by message_session_sequence_idx
          where session_id = ?
          order by sequence desc, time_created desc, id desc
          limit ?
        `).all(id, bounded + 1) as Array<{ id: string; data: string }>;
        const complete = rows.length <= bounded;
        const pageRows = rows.slice(0, bounded).reverse();
        const messages = new Map<string, ZcodeMessage>();
        for (const row of pageRows) {
          const data = JSON.parse(row.data) as Record<string, unknown>;
          messages.set(row.id, {
            info: { ...data, messageId: row.id } as ZcodeMessage["info"],
            parts: [],
          });
        }
        if (pageRows.length === 0) {
          db.exec("COMMIT");
          transactionOpen = false;
          return { sessionId: id, source: "native-db", messages: [], complete: true };
        }
        const placeholders = pageRows.map(() => "?").join(",");
        const partRows = db.prepare(`
          select message_id as messageId, data
          from part
          where session_id = ? and message_id in (${placeholders})
          order by message_id, sequence, time_created, id
        `).all(id, ...pageRows.map((row) => row.id)) as Array<{ messageId: string; data: string }>;
        for (const row of partRows) {
          const message = messages.get(row.messageId);
          if (!message) continue;
          message.parts!.push(JSON.parse(row.data) as Record<string, unknown>);
        }
        const page = {
          sessionId: id,
          source: "native-db" as const,
          messages: pageRows.map((row, index) => mapMessage(messages.get(row.id)!, index)),
          complete,
        };
        db.exec("COMMIT");
        transactionOpen = false;
        return page;
      } finally {
        if (transactionOpen) {
          try { db.exec("ROLLBACK"); } catch { /* the read failed; no partial page is returned */ }
        }
        db.close();
      }
    } catch {
      return null;
    }
  }

  async resumeSession(id: string): Promise<{ ok: boolean; error?: string }> {
    try {
      // The HTTP resume route can be the first exact-session operation after
      // restart. Resolve only this native row; never use the daemon's CWD for
      // a session belonging to another workspace.
      if (!this.sessionWorkspaces.has(id) && existsSync(this.localDbPath)) {
        const { DatabaseSync } = await import("node:sqlite");
        const db = new DatabaseSync(this.localDbPath, { readOnly: true });
        try {
          const columns = new Set((db.prepare("pragma table_info(session)").all() as Array<{name:string}>).map(row => row.name));
          if (columns.has("directory")) {
            const row = db.prepare(`select directory, ${columns.has("workspace_id") ? "workspace_id" : "null as workspace_id"} from session where id = ?`).get(id) as {directory?:string;workspace_id?:string} | undefined;
            if (row?.directory) {
              const workspace = this.workspace(row.directory);
              if (row.workspace_id) workspace.workspaceIdentity = row.workspace_id;
              this.sessionWorkspaces.set(id, workspace);
            }
          }
        } finally { db.close(); }
      }
      const workspace = this.sessionWorkspaces.get(id) || this.workspace();
      const snapshot = await this.callAgent("resumeSession", { ...workspace, sessionId: id });
      this.sessionWorkspaces.set(id, workspace);
      if (sessionInfoFromPayload(snapshot)?.sessionId !== id) throw new Error("ZCode resumeSession returned a different or missing sessionId");
      const eventSeq = record(record(snapshot).runtime).eventSeq;
      if (typeof eventSeq === "number") this.sessionEventCursors.set(id, eventSeq);
      this.ensureSessionEventSubscription(id, workspace, typeof eventSeq === "number" ? eventSeq : undefined);
      return { ok: true };
    } catch (error) {
      if (isLegacyNativeMessageSourceError(error)) {
        try {
          const workspace = this.sessionWorkspaces.get(id) || this.workspace();
          const snapshot = await this.readSnapshot(id, workspace, 1);
          if (sessionInfoFromPayload(snapshot)?.sessionId === id) {
            this.sessionWorkspaces.set(id, workspace);
            this.ensureSessionEventSubscription(id, workspace);
            return { ok: true };
          }
        } catch { /* Preserve failure without repeating native resume. */ }
      }
      return isInactiveSessionError(error)
        ? terminalInactiveResult(id, error)
        : { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  /** Passive native capabilities for an explicitly pinned new-session model. */
  async readCreateModelCatalog(): Promise<Record<string, unknown>> {
    if (!this.nativeReadWithoutActivation || !this.isReady()) {
      throw new Error("Create model catalog requires an existing ready official ZCode server");
    }
    return this.readNativeModelCatalog(this.workspace());
  }

  async listModels(): Promise<string[]> {
    const configured = [...this.modelIds];
    if (this.useLocalConfig) {
      try {
        const raw = JSON.parse(await readFile(join(homedir(), ".zcode", "cli", "config.json"), "utf8")) as ZcodeLocalConfig;
        configured.push(...zcodeConfiguredModels(raw));
      } catch { /* local CLI config is optional */ }
    }
    // Model refresh is passive discovery: never initialize/spawn the stdio
    // app-server just to populate dashboard metadata. Query live state only
    // when an explicit control action has already initialized the adapter.
    if (!this.isReady()) return [...new Set(configured)];
    try {
      const state = record(await Promise.race([
        this.readNativeModelCatalog(this.workspace()),
        new Promise<never>((_, reject) => setTimeout(() => reject(new Error("ZCode model catalog timeout")), 2_500)),
      ]));
      const settingsModel = record(record(state.settings).model);
      const available = Array.isArray(settingsModel.available) ? settingsModel.available : [];
      const models = available.map(modelNameFromCatalogEntry).filter((model): model is string => Boolean(model));
      return [...new Set([...models, ...configured])];
    } catch {
      return [...new Set(configured)];
    }
  }

  /** Read the native provider registry; workspace config can be empty until a task is selected. */
  private async readNativeModelCatalog(_workspace: ZcodeWorkspaceRef): Promise<Record<string, unknown>> {
    const view = record(await this.client.call("model-selection", "getView", []));
    const providers = Array.isArray(view.providers) ? view.providers.map(record) : [];
    const available = providers.flatMap(provider => {
      const providerId = nonEmptyString(provider.providerId);
      const models = Array.isArray(provider.models) ? provider.models.map(record) : [];
      return models.flatMap(model => {
        const modelId = nonEmptyString(model.modelId), config = record(model.config);
        if (!providerId || !modelId || config.enabled === false) return [];
        const spec = record(record(config.optionSpecs).reasoningLevel);
        const levels = Array.isArray(spec.values) ? spec.values.filter((value): value is string => typeof value === "string") : [];
        return [{ ref: { providerId, modelId }, label: modelId, reasoning: { levels: levels.map(value => ({ value })) } }];
      });
    });
    return { settings: { model: { available } } };
  }

  private workspace(cwd = this.cwd): ZcodeWorkspaceRef {
    const canonical = resolve(cwd);
    return { workspacePath: canonical, workspaceIdentity: canonical, workspaceKey: canonical };
  }

  /**
   * Workspaces to probe for sessions. The app-server scopes every call by
   * workspaceKey, so a daemon rooted at one directory cannot see sessions
   * from other workspaces. The zcode tasks index (workspace_path per task)
   * and the coordination-notes store (each author's cwd) together form a
   * cross-workspace directory of live workspaces.
   */
  private async workspaceCandidates(explicitCwd?: string): Promise<ZcodeWorkspaceRef[]> {
    if (explicitCwd) return [this.workspace(explicitCwd)];
    const candidates: ZcodeWorkspaceRef[] = [this.workspace()];
    const push = (value: unknown) => {
      if (typeof value !== "string" || value.length === 0) return;
      try {
        const ref = this.workspace(value);
        if (!existsSync(ref.workspacePath)) return;
        if (!candidates.some((c) => c.workspaceKey === ref.workspaceKey)) candidates.push(ref);
      } catch {
        // Unresolvable path: skip this candidate.
      }
    };
    try {
      const notesPath = process.env.AGENT_HERDER_COORDINATION_NOTES
        || join(homedir(), ".local", "state", "agent-herder", "coordination-notes.json");
      const raw = JSON.parse(readFileSync(notesPath, "utf8")) as { notes?: Array<{ cwd?: string }> };
      for (const note of raw.notes ?? []) push(note.cwd);
    } catch {
      // Missing or unreadable notes store: fall through to the tasks index.
    }
    try {
      const dbPath = process.env.ZCODE_TASKS_INDEX_DB
        || join(homedir(), ".zcode", "v2", "tasks-index.sqlite");
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(dbPath, { readOnly: true });
      try {
        const rows = db.prepare(
          "select workspace_path from tasks where workspace_path is not null order by created_at desc limit 20"
        ).all();
        for (const row of rows) push((row as { workspace_path?: unknown }).workspace_path);
      } finally {
        db.close();
      }
    } catch {
      // Tasks index unavailable (older zcode builds): notes candidates still apply.
    }
    return candidates;
  }

  private async readSnapshot(id: string, workspace: ZcodeWorkspaceRef, messageLimit?: number): Promise<ZcodeSnapshot> {
    const read = (limit?: number) => this.callAgent("readSession", {
      ...workspace, runtimePolicy: "existing-only", sessionId: id,
      ...(limit !== undefined ? { messageLimit: limit } : {}),
    }) as Promise<ZcodeSnapshot>;
    try { return await read(messageLimit); }
    catch (error) {
      // Native output validation rejects some historical source labels. Keep
      // the native history intact and read only the current-state snapshot.
      if (messageLimit === 1 || !isLegacyNativeMessageSourceError(error)) throw error;
      return read(1);
    }
  }

  private conversationLoads = new Map<string, Promise<ZcodeSnapshot>>();

  private async readConversationBaseline(id: string, allowResume = true): Promise<ZcodeSnapshot> {
    const workspace = this.sessionWorkspaces.get(id) || this.workspace();
    try {
      const snapshot = await this.readSnapshot(id, workspace);
      if (sessionInfoFromPayload(snapshot)?.sessionId !== id) throw new Error("Native read returned a different sessionId");
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (!allowResume && zcodeTranscriptFailure(error) === "runtime_not_ready") {
        throw Object.assign(new Error("Существующая ZCode-сессия не загружена; требуется отдельная проверенная lifecycle-операция, сообщение не отправлено."), {
          code: "ZCODE_SESSION_LOAD_REQUIRES_CAS",
        });
      }
      // Only explicit absence can permit a prompt-free same-ID load for
      // read-only callers. Delivery opts out because session/resume has no
      // queue CAS; timeout/disconnect is unknown and never triggers replay.
      if (!["proto.sessionNotFound","ZCODE_AGENT_RUNTIME_UNAVAILABLE"].includes(String(record(error).code)) && !/\bSession not found\b|proto\.sessionNotFound|^ZCode Agent runtime is not running\.$/.test(message)) throw error;
      if (!allowResume) {
        throw Object.assign(new Error("Существующая ZCode-сессия не загружена; session/resume не имеет CAS для сохранения native queue, сообщение не отправлено."), {
          code: "ZCODE_SESSION_LOAD_REQUIRES_CAS",
        });
      }
      let loading = this.conversationLoads.get(id);
      if (!loading) {
        loading = (async () => {
          if (await getHumanStopStore().isHeld("zcode", id)) throw new Error("Чат явно остановлен; загрузка запрещена.");
          this.sessionWorkspaces.set(id, workspace);
          const result = await this.resumeSession(id);
          if (!result.ok) throw new Error(result.error || "Same-ID native load failed");
          const snapshot = await this.readSnapshot(id, workspace);
          if (sessionInfoFromPayload(snapshot)?.sessionId !== id) throw new Error("Loaded native session identity mismatch");
          return snapshot;
        })();
        this.conversationLoads.set(id, loading);
        void loading.finally(() => {this.conversationLoads.delete(id);}).catch(() => {});
      }
      return loading;
    }
  }

  private async readCurrentSnapshot(sessionId: string): Promise<ZcodeSnapshot | undefined> {
    for (const workspace of await this.workspaceCandidates(this.sessionWorkspaces.get(sessionId)?.workspacePath)) {
      try {
        const snapshot = await this.readSnapshot(sessionId, workspace);
        if (sessionInfoFromPayload(snapshot)?.sessionId !== sessionId) continue;
        this.sessionWorkspaces.set(sessionId, workspace);
        if (typeof snapshot.runtime?.eventSeq === "number") this.sessionEventCursors.set(sessionId, snapshot.runtime.eventSeq);
        return snapshot;
      } catch {
        // Try the next workspace known to the native session index.
      }
    }
    // Preserve the existing send/resume path when no workspace exposes a snapshot.
    return undefined;
  }

  private pendingPermissionError(snapshot: ZcodeSnapshot | undefined): string | undefined {
    const pendingRequestIds = record(record(snapshot).runtime).pendingRequestIds;
    return Array.isArray(pendingRequestIds) && pendingRequestIds.length > 0
      ? "ZCode ожидает вашего разрешения. Ответьте на запрос в этой сессии, затем продолжите работу."
      : undefined;
  }

  private ensureSessionEventSubscription(sessionId: string, workspace: ZcodeWorkspaceRef, afterSeq = this.sessionEventCursors.get(sessionId) ?? 0): void {
    const hasTurnWaiter = [...this.turnStartWaiters.keys()].some((key) => key.startsWith(`${sessionId}:`));
    if (this.sessionEventUnsubscribers.has(sessionId) || !this.client.listen || (this.eventListeners.size === 0 && !hasTurnWaiter)) return;
    let active = true;
    this.sessionEventUnsubscribers.set(sessionId, () => { active = false; });
    void this.client.start().then(() => {
      const stillHasTurnWaiter = [...this.turnStartWaiters.keys()].some((key) => key.startsWith(`${sessionId}:`));
      if (!active || (this.eventListeners.size === 0 && !stillHasTurnWaiter) || !this.client.listen) return;
      const unsubscribe = this.client.listen("zcode-agent", "onDynamicSessionEvent", {
        sessionId,
        workspacePath: workspace.workspacePath,
        workspaceIdentity: workspace.workspaceIdentity,
        deliveryKind: "replayable",
        afterSeq,
        includeSnapshot: true,
      }, (payload) => {
        if (!active) return;
        const task = (async () => {
          if (!active) return;
          const event = normalizeZcodeTaskEvent(sessionId, payload);
          if (event) {
            if (event.kind === "turn.failed" && this.useLocalTurnMetadata) {
              const [snapshot, boundary] = await Promise.all([
                this.readCurrentSnapshot(sessionId),
                this.readLocalTurnBoundary(sessionId),
              ]);
              const quotaFailure = snapshot
                ? zcodeQuotaFailureFromSnapshot(sessionId, snapshot, boundary?.turn, event)
                : undefined;
              if (quotaFailure) {
                event.data = { ...event.data, turnId: quotaFailure.nativeTurnId, inputId: quotaFailure.inputId, quotaFailure };
              }
            }
            const inputId = nonEmptyString(record(event.data).inputId);
            const nativeResultType = nonEmptyString(record(event.data).nativeResultType);
            const cancelled = nativeResultType === "cancelled";
            if (cancelled) this.clearQueuedPrompts(sessionId);
            const runtimeStopTurn = nonEmptyString(record(record(event.data).automationStop).turnId);
            let parentLossCancellation=false;
            const owner=this.observedActiveTurns.get(sessionId)?.workspaceCrash?.owner;
            if(cancelled&&owner&&event.data?.automationStop
              &&nativeOwnerCancellationMatches(this.localDbPath,sessionId,owner,runtimeStopTurn,event.at,inputId,this.workspaceProcessProbe)){
              await getHumanStopStore().ignoreNativeStop('zcode',sessionId,event.data.automationStop as unknown as AutomationStopMarker);
              if(!active)return;
              delete event.data.automationStop;event.data.herderRuntimeOwnerLost=true;parentLossCancellation=true;
            }
            const shutdown = cancelled && runtimeStopTurn && this.ownedShutdownTurns.has(`${sessionId}:${runtimeStopTurn}`) ? (await getHumanStopStore().ownedZcodeShutdowns()).find(
              p => p.sessionId === sessionId && p.turnId === runtimeStopTurn && Date.now() >= p.at && Date.now() - p.at <= 120000) : undefined;
            if (shutdown && event.data?.automationStop) {
              await getHumanStopStore().ignoreNativeStop('zcode', sessionId, event.data.automationStop as unknown as AutomationStopMarker);
              delete event.data.automationStop;
              event.data.herderRuntimeShutdown = true;
              event.kind = "process.disconnected";
              event.status = "error";
              event.nativeType = "owned-runtime-stopping";
            }
            if (cancelled && this.isRecentHerderCancellation(sessionId, nonEmptyString(record(record(event.data).automationStop).turnId))) {
              if (event.data) {
                const marker = record(event.data.automationStop) as unknown as AutomationStopMarker;
                try {
                  await getHumanStopStore().ignoreNativeStop("zcode", sessionId, marker);
                  if (!active) return;
                  delete event.data.automationStop;
                  event.data.herderCancellation = true;
                } catch (error) {
                  console.error(`[agent-herder] failed to persist internal ZCode cancellation evidence: ${error instanceof Error ? error.message : String(error)}`);
                }
              }
            }
            if (!active) return;
            let hookPrimaryCompletion = false;
            if (event.kind === "turn.started") {
              const turnId = nonEmptyString(record(event.data).turnId);
              if (turnId || inputId) this.observedActiveTurns.set(sessionId, { ...this.observedActiveTurns.get(sessionId), ...(turnId ? { turnId } : {}), ...(inputId ? { inputId } : {}) });
            } else if (event.kind === "turn.completed" || event.kind === "turn.failed" || event.kind === "session.deleted") {
              const observed = this.observedActiveTurns.get(sessionId);
              const turnId = nonEmptyString(record(event.data).turnId);
              const matches = observed?.turnId && turnId
                ? observed.turnId === turnId
                : !!observed?.inputId && !!inputId && observed.inputId === inputId;
              // Model-turn completion is a technical receipt, not the explicit
              // Stop success that owns hook-primary business completion. Native
              // cancellation keeps its existing human-stop evidence path.
              hookPrimaryCompletion = event.kind === "turn.completed" && (!cancelled||parentLossCancellation) && observed?.hookStarted === true && !!matches;
              if (!hookPrimaryCompletion && (!observed || matches)) this.observedActiveTurns.delete(sessionId);
            }
            if (inputId) {
              const waiterKey = `${sessionId}:${inputId}`;
              const waiter = this.turnStartWaiters.get(waiterKey);
              if (waiter && (event.kind === "turn.started" || event.kind === "turn.completed" || event.kind === "turn.failed")) {
                this.turnStartWaiters.delete(waiterKey);
                waiter(event.kind === "turn.failed"
                  ? { ok: false, error: admittedNativeTurnFailure(sessionId, {
                    payload: {
                      error: {
                        code: nonEmptyString(record(event.data).nativeErrorCode),
                        message: nonEmptyString(record(event.data).nativeErrorMessage),
                      },
                    },
                  }) }
                  : { ok: true, turnId: nonEmptyString(record(event.data).turnId) });
              }
            }
            if (!hookPrimaryCompletion) this.emitEvent(event);
            if (!cancelled && (event.kind === "turn.completed" || event.kind === "turn.failed")) this.scheduleQueuedPromptFlush(sessionId, 0);
          }
        })().catch((error) => {
          console.error(`[agent-herder] ZCode event handling failed for ${sessionId}: ${error instanceof Error ? error.message : String(error)}`);
        });
        this.sessionEventTasks.add(task);
        void task.finally(() => this.sessionEventTasks.delete(task));
      });
      this.sessionEventUnsubscribers.set(sessionId, () => { active = false; unsubscribe(); });
      this.emitEvent({ kind: "process.connected", harness: "zcode", nativeType: "event-subscription-ready", data: { transport: "app-server-events" } });
    }).catch((error) => {
      this.sessionEventUnsubscribers.delete(sessionId);
      this.emitEvent({ kind: "process.disconnected", harness: "zcode", nativeType: "event-subscription-error", data: { transport: "app-server-events", error: error instanceof Error ? error.message : String(error) } });
    });
  }

  private clearQueuedPrompts(sessionId: string): void {
    this.queuedPrompts.delete(sessionId);
    const timer = this.queuedPromptTimers.get(sessionId);
    if (timer) clearTimeout(timer);
    this.queuedPromptTimers.delete(sessionId);
  }

  private isRecentHerderCancellation(sessionId: string, turnId?: string): boolean {
    const request = this.locallyCancelledSessions.get(sessionId);
    if (!request || Date.now() - request.requestedAt > 60_000) {
      this.locallyCancelledSessions.delete(sessionId);
      return false;
    }
    if (!request.turnId || !turnId || request.turnId !== turnId) return false;
    this.locallyCancelledSessions.delete(sessionId);
    return true;
  }

  private emitEvent(event: HarnessEvent): void {
    const compact = event.sessionId ? this.compactingSessions.get(event.sessionId) : undefined;
    if (compact && compact.expiresAt < Date.now()) this.compactingSessions.delete(event.sessionId!);
    if (compact && compact.expiresAt >= Date.now() && (event.data?.inputId === compact.inputId || (compact.turnId && event.data?.turnId === compact.turnId))) {
      event = { ...event, data: { ...event.data, maintenance: "compact" } };
      if (event.kind === "turn.started" && typeof event.data?.turnId === "string") compact.turnId = event.data.turnId;
      if (event.kind === "turn.completed" || event.kind === "turn.failed") this.compactingSessions.delete(event.sessionId!);
    }
    const normalized = { ...event, at: event.at ?? new Date().toISOString() };
    for (const listener of [...this.eventListeners]) {
      try { listener(normalized); } catch { /* isolate listeners */ }
    }
  }

  private scheduleQueuedPromptFlush(sessionId: string, delayMs = 1_000): void {
    if (this.queuedPromptTimers.has(sessionId) || this.queuedPromptFlushes.has(sessionId)) return;
    const timer = setTimeout(() => {
      this.queuedPromptTimers.delete(sessionId);
      void this.flushQueuedPrompt(sessionId);
    }, delayMs);
    timer.unref?.();
    this.queuedPromptTimers.set(sessionId, timer);
  }

  private async waitForTurnStart(
    sessionId: string,
    workspace: ZcodeWorkspaceRef,
    inputId: string,
    message: string,
    baseline: ZcodeSnapshot | undefined,
    acceptedStateRevision: number | undefined,
  ): Promise<TurnStartResult> {
    const waiterKey = `${sessionId}:${inputId}`;
    let resolveEvent!: (result: TurnStartResult) => void;
    const eventResult = new Promise<TurnStartResult>((resolve) => { resolveEvent = resolve; });
    this.turnStartWaiters.set(waiterKey, resolveEvent);
    this.ensureSessionEventSubscription(sessionId, workspace);
    const deadline = Date.now() + this.turnStartTimeoutMs;
    let lastReadError: string | undefined;
    let eventHistoryUnavailable = false;
    let keepArmed = false;
    try {
      do {
        if (!eventHistoryUnavailable) {
          try {
            const events = sessionEventsFromPayload(await this.callAgent("readSessionEvents", {
              ...workspace,
              sessionId,
              ...(typeof baseline?.runtime?.eventSeq === "number" ? { afterSeq: baseline.runtime.eventSeq } : {}),
              limit: 200,
            }));
            for (const event of events) {
              const payload = record(event.payload);
              if (nonEmptyString(payload.inputId) !== inputId) continue;
              const type = nonEmptyString(event.type);
              if (type === "turn.started" || type === "turn.completed") {
                return { ok: true, turnId: nonEmptyString(event.turnId) || nonEmptyString(payload.turnId) };
              }
              if (type === "turn.failed") {
                return { ok: false, error: admittedNativeTurnFailure(sessionId, event) };
              }
            }
            lastReadError = undefined;
          } catch (error) {
            lastReadError = error instanceof Error ? error.message : String(error);
            eventHistoryUnavailable = true;
          }
        }
        if (eventHistoryUnavailable && this.useLocalTurnMetadata) {
            const native=zcodeNativeAdmission(this.localDbPath,sessionId,[inputId]);
            if(native.state==='started'){
              const identity={turnId:native.turnId,inputId};
              if(native.turnId&&this.client.callIfReady){
                try{
                  const fresh=record(await this.client.callIfReady('zcode-agent','readSession',[{...workspace,sessionId,runtimePolicy:'existing-only',messageLimit:1}]));
                  if(sessionInfoFromPayload(fresh)?.sessionId===sessionId&&record(fresh.runtime).activeTurnId===native.turnId
                    &&ownedZcodeActiveInput(this.localDbPath,sessionId,identity))this.observedActiveTurns.set(sessionId,identity);
                }catch{ /* Historical receipt remains accepted; unknown active ownership is not adopted. */ }
              }
              return {ok:true,turnId:native.turnId};
            }
            if(native.state==='failed')return {ok:false,error:'Точный принятый native turn завершился ошибкой или отменой; повторная отправка запрещена.'};
        }
        if (eventHistoryUnavailable && baseline) {
          try {
            const snapshot = await this.readSnapshot(sessionId, workspace);
            if (snapshotConfirmsPromptTurnStarted(snapshot, baseline, inputId, message, acceptedStateRevision)) {
              return { ok: true };
            }
          } catch (error) {
            lastReadError = error instanceof Error ? error.message : String(error);
          }
        }
        const remainingMs = deadline - Date.now();
        if (remainingMs <= 0) break;
        const signalled = await Promise.race([
          eventResult,
          new Promise<undefined>((resolve) => setTimeout(resolve, Math.min(250, remainingMs))),
        ]);
        if (signalled) return signalled;
      } while (Date.now() < deadline);
      keepArmed = true;
      return {
        ok: false,
        pending: true,
        error: `ZCode accepted prompt for ${sessionId}, but turn start was not observed${lastReadError ? ` (${lastReadError})` : ""}`,
      };
    } finally {
      if (!keepArmed && this.turnStartWaiters.get(waiterKey) === resolveEvent) this.turnStartWaiters.delete(waiterKey);
    }
  }

  private async flushQueuedPrompt(sessionId: string): Promise<void> {
    if (this.queuedPromptFlushes.has(sessionId)) return;
    const queue = this.queuedPrompts.get(sessionId);
    if (!queue?.length) return;
    const queuedPrompt = queue[0];
    const queuedMessage = queuedPrompt.message;
    let nextDelayMs = 0;
    this.queuedPromptFlushes.add(sessionId);
    try {
      let baseline = await this.readCurrentSnapshot(sessionId);
      const permissionError = this.pendingPermissionError(baseline);
      if (permissionError) {
        console.error(`[agent-herder] ${permissionError}`);
        nextDelayMs = 60_000;
        return;
      }
      if (await this.queuedPromptHeld(sessionId)) {
        this.queuedPrompts.delete(sessionId);
        return;
      }
      let workspace = this.sessionWorkspaces.get(sessionId) || this.workspace();
      let acceptedInputId: string | undefined;
      let acceptedStateRevision: number | undefined;
      const rememberQueuedGeneratedPrompt = async (turnId?: string): Promise<void> => {
        if (queuedPrompt.origin === "human") return;
        await getHumanStopStore().rememberGeneratedPrompt("zcode", sessionId, queuedMessage, turnId);
      };
      const bindQueuedGeneratedPromptTurn = async (turnId: string | undefined): Promise<void> => {
        if (!turnId || queuedPrompt.origin === "human") return;
        try {
          await rememberQueuedGeneratedPrompt(turnId);
        } catch (error) {
          console.error(`[agent-herder] failed to bind queued ZCode prompt turn for ${sessionId}: ${error instanceof Error ? error.message : String(error)}`);
        }
      };
      try {
        await rememberQueuedGeneratedPrompt();
        const inputId = zcodeInputId(randomUUID(), queuedPrompt.origin);
        const ack = record(await this.callAgent("sendPrompt", {
          ...workspace,
          sessionId,
          inputId,
          content: queuedMessage,
        }));
        if (ack.accepted !== true) throw new Error("ZCode sendPrompt did not acknowledge prompt admission");
        acceptedInputId = inputId;
        acceptedStateRevision = typeof ack.stateRevision === "number" ? ack.stateRevision : undefined;
        const ackTurnId = nonEmptyString(ack.turnId) || nonEmptyString(record(ack.turn).id);
        await bindQueuedGeneratedPromptTurn(ackTurnId);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (/prompt is already running/i.test(message)) {
          nextDelayMs = 1_000;
          return;
        }
        if (isInactiveSessionError(error)) {
          const resumed = await this.resumeSession(sessionId);
          if (resumed.ok) {
            try {
              baseline = await this.readCurrentSnapshot(sessionId);
              const retryPermissionError = this.pendingPermissionError(baseline);
              if (retryPermissionError) {
                console.error(`[agent-herder] ${retryPermissionError}`);
                nextDelayMs = 60_000;
                return;
              }
              if (await this.queuedPromptHeld(sessionId)) {
                this.queuedPrompts.delete(sessionId);
                return;
              }
              workspace = this.sessionWorkspaces.get(sessionId) || workspace;
              await rememberQueuedGeneratedPrompt();
              const inputId = zcodeInputId(randomUUID(), queuedPrompt.origin);
              const ack = record(await this.callAgent("sendPrompt", {
                ...workspace,
                sessionId,
                inputId,
                content: queuedMessage,
              }));
              if (ack.accepted !== true) throw new Error("ZCode sendPrompt did not acknowledge prompt admission");
              acceptedInputId = inputId;
              acceptedStateRevision = typeof ack.stateRevision === "number" ? ack.stateRevision : undefined;
              const ackTurnId = nonEmptyString(ack.turnId) || nonEmptyString(record(ack.turn).id);
              await bindQueuedGeneratedPromptTurn(ackTurnId);
            } catch (retryError) {
              const retryMessage = retryError instanceof Error ? retryError.message : String(retryError);
              if (/prompt is already running/i.test(retryMessage)) {
                nextDelayMs = 1_000;
                return;
              }
              if (!isInactiveSessionError(retryError)) {
                console.error(`[agent-herder] queued ZCode prompt failed for ${sessionId}: ${retryMessage}`);
                nextDelayMs = 5_000;
                return;
              }
              console.error(`[agent-herder] ${terminalInactiveResult(sessionId, retryError).error}; dropping queued prompts`);
              this.queuedPrompts.delete(sessionId);
              return;
            }
          } else {
            if (!isInactiveSessionError(resumed.error)) {
              console.error(`[agent-herder] queued ZCode prompt resume failed transiently for ${sessionId}: ${resumed.error || "ZCode native resume failed"}`);
              nextDelayMs = 5_000;
              return;
            }
            console.error(`[agent-herder] ${terminalInactiveResult(sessionId, resumed.error).error}; dropping queued prompts`);
            this.queuedPrompts.delete(sessionId);
            return;
          }
        } else {
          console.error(`[agent-herder] queued ZCode prompt failed for ${sessionId}: ${message}`);
          nextDelayMs = 5_000;
          return;
        }
      }
      if (!acceptedInputId) return;
      queue.shift();
      if (queue.length === 0) this.queuedPrompts.delete(sessionId);
      const started = await this.waitForTurnStart(sessionId, workspace, acceptedInputId, queuedMessage, baseline, acceptedStateRevision);
      if (started.ok) await bindQueuedGeneratedPromptTurn(started.turnId);
      if (!started.ok) {
        console.error(`[agent-herder] queued ZCode prompt admission was not followed by a turn for ${sessionId}: ${started.error || "unknown error"}`);
      }
      await this.persistDesiredSessionTitle(sessionId);
    } catch (error) {
      nextDelayMs = 5_000;
      console.error(`[agent-herder] queued ZCode prompt preflight failed for ${sessionId}: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      this.queuedPromptFlushes.delete(sessionId);
      if (this.queuedPrompts.get(sessionId)?.length) this.scheduleQueuedPromptFlush(sessionId, nextDelayMs);
    }
  }

  private async queuedPromptHeld(sessionId: string): Promise<boolean> {
    const fresh = await this.getSession(sessionId);
    if (fresh) return getHumanStopStore().observe(fresh);
    return getHumanStopStore().isHeld("zcode", sessionId);
  }

  private async callAgent(method: string, ...args: unknown[]): Promise<unknown> {
    await this.client.start();
    return this.client.call("zcode-agent", method, args);
  }

  private async resolveModelRef(model: string, currentProviderId?: string): Promise<ZcodeModelRef | undefined> {
    if (this.useLocalConfig) {
      try {
        const config = JSON.parse(await readFile(join(homedir(), ".zcode", "cli", "config.json"), "utf8")) as ZcodeLocalConfig;
        const configured = resolveConfiguredZcodeModel(model, config);
        if (configured) return configured;
      } catch { /* local CLI config is optional */ }
    }
    const requested = parseModelName(model, currentProviderId);
    if (!requested) return undefined;

    // A listed model may use a configured provider name while the native
    // registry requires its stable provider ID. Resolve that name against the
    // same registry used for model discovery; preserve explicit native IDs.
    try {
      await this.client.start();
      const view = record(await this.client.call("model-selection", "getView", []));
      const providers = Array.isArray(view.providers) ? view.providers.map(record) : [];
      const aliasMatches = providers.flatMap((provider) => {
        const providerId = nonEmptyString(provider.providerId);
        const providerName = nonEmptyString(provider.providerName);
        if (!providerId || !providerName || providerName.toLowerCase() !== requested.providerId.toLowerCase()) return [];
        const models = Array.isArray(provider.models) ? provider.models.map(record) : [];
        return models.some((entry) => nonEmptyString(entry.modelId) === requested.modelId && record(entry.config).enabled !== false)
          ? [{ ...requested, providerId }]
          : [];
      });
      if (aliasMatches.length === 1) return aliasMatches[0];
      if (aliasMatches.length > 1) return undefined;
    } catch { /* Registry lookup is optional for explicit provider IDs. */ }

    return requested;
  }

  private async callTask(method: string, ...args: unknown[]): Promise<unknown> {
    await this.client.start();
    return this.client.call("zcode-task", method, args);
  }
}
