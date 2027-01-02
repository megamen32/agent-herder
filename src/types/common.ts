import type { TaskOptions, SettingsDecision } from "../effort-tier-policy.js";
// ===== Shared types for all agent harness adapters =====

import { hostname } from "node:os";

export type HarnessType = "opencode" | "claude" | "codex" | "qoder" | "hermes" | "zcode" | "fast-agent" | "chatgpt" | "zai" | "browser-chat" | "minimax-code";

export type AgentStatus =
  | "running"      // actively processing
  | "idle"         // waiting, no prompt pending
  | "needs_input"  // blocked on permission prompt or question
  | "stopped"      // finished or aborted
  | "error";       // crashed

export interface SessionServiceTierState {
  sessionId: string;
  scope: "session";
  canSet: boolean;
  serviceTier?: "normal" | "fast";
  nativeServiceTier?: string | null;
  observedAt?: string;
  appliesTo: "subsequent-turns";
  reason?: string;
}

export type SessionServiceTierResult = ControlResult & {
  serviceTier?: "normal" | "fast";
  nativeServiceTier?: string | null;
  appliesTo: "subsequent-turns";
};

export type SessionLineageKind = "root" | "subagent" | "external" | "unknown";

export interface SessionLineage {
  kind: SessionLineageKind;
  parentId?: string;
  role?: string;
  task?: string;
}

export interface SessionMessagePart {
  type: "text" | "thinking" | "tool_call" | "tool_result" | "image";
  imageUrl?: string;
  fileName?: string;
  text?: string;
  name?: string;
  input?: unknown;
  output?: string;
  error?: boolean;
}

export interface SessionMessageView {
  /** Execution model observed on this native message. */
  model?: string;
  id: string;
  /** Actual native message ID; absent for a synthetic display ID. */
  nativeMessageId?: string;
  /** Verified native synthetic input, distinct from a human user message. */
  nativeInputType?: "synthetic";
  /** Exact native command anchor, preserved without deriving a request key. */
  sourceCommandId?: string;
  /** Exact session identity when present in the native message itself. */
  sessionId?: string;
  role: "user" | "assistant" | "tool" | "system";
  /** Native turn identity; absent when the transcript does not prove it. */
  turnId?: string;
  phase?: string;
  /** Native message completion status; a final channel alone does not prove completion. */
  completionStatus?: string;
  /** Explicit native end-of-turn marker, preserved without inferring from role/channel. */
  endTurn?: boolean;
  /** Native input→result parent linkage; absent when the harness does not prove it. */
  nativeParentMessageId?: string;
  /**
   * The admitted input identity of a user message; absent when the harness
   * does not prove it. It is what binds one native message to the delivery
   * that caused it.
   */
  inputId?: string;
  timestamp?: string;
  text?: string;
  parts: SessionMessagePart[];
}

/** A native item and its containing turn from thread/items/list. */
export interface CodexHistoryItem {
  turnId: string;
  item: { id: string; type: string; [field: string]: unknown };
  startedAtMs?: number | null;
  completedAtMs?: number | null;
}
export type CodexHistoryPage =
  | { data: CodexHistoryItem[]; nextCursor?: string | null }
  | { events: Omit<import("../web-ui/fleet/RemoteSessionView.js").NativeTranscriptEvent, "sequence">[]; nextCursor: string | null };

/** A native history page whose completeness is backed by its owner store. */
export interface SessionMessageHistoryPage {
  sessionId: string;
  source: "native-db";
  messages: SessionMessageView[];
  complete: boolean;
}

export type SessionHistorySource = "acp-load" | "observed-cli-output" | "session-convert" | "live-cache" | "unavailable";

export type AgentControlOperation =
  | "cancelTurn"
  | "detach"
  | "resume"
  | "terminate"
  | "recover"
  | "fork"
  | "modelSwitch"
  | "subagents"
  | "events";

export type HarnessEventKind =
  | "session.created"
  | "session.updated"
  | "session.deleted"
  | "turn.started"
  | "turn.completed"
  | "turn.failed"
  | "message.updated"
  | "permission.requested"
  | "permission.resolved"
  | "model.changed"
  | "process.connected"
  | "process.disconnected";

export interface HarnessEvent {
  completionState?: import("../session-completion.js").CodexTurnState;
  kind: HarnessEventKind;
  harness: HarnessType;
  sessionId?: string;
  at?: string;
  nativeType?: string;
  status?: AgentStatus;
  messageId?: string;
  permissionId?: string;
  data?: Record<string, unknown>;
}

export interface HarnessEventSourceHealth {
  mode: "native" | "polling";
  connected: boolean;
  lastEventAt?: string;
  reconnects: number;
  lastError?: string;
}

export interface HarnessCapabilities {
  /** Send and stop require the caller's stable inputId. */
  stableInputIdRequired?: boolean;
  imageInput?: boolean;
  fileInput?: boolean;
  steer?: boolean; serviceTier?: boolean; composerGoal?: boolean; autopilot?: boolean; continueByMessage?: boolean; pollHistory?: boolean; indexedSearch?: boolean; attachmentCaptionRequired?: boolean; queueProcessing?: boolean;
  cancelTurn: boolean;
  detach: boolean;
  resume: boolean;
  terminate: boolean;
  recover: boolean;
  fork: boolean;
  modelSwitch: boolean;
  subagents: boolean;
  events: boolean;
  /** Move-to-project is supported (ChatGPT Projects). The Web UI shows a
  // "Переместить в проект" action only for harnesses with this capability. */
  projects?: boolean;
}

export interface NativeSessionSettings {
  model: string | null;
  reasoningEffort: string | null;
  serviceTier: CodexServiceTier | null;
  sandbox: unknown;
  approvalPolicy: unknown;
}

export interface ClaudeEffectiveSettings {
  model?: string;
  effort?: string;
  permissionMode?: string;
  thinkingBudget: number | null;
}

export type EffectiveSessionSettings = NativeSessionSettings | ClaudeEffectiveSettings;

export interface SendMessageResult {
  settingsDecision?: SettingsDecision;
  effectiveSettings?: NativeSessionSettings;
  /** Explicit native admission state; accepted IDs dominate contradictory flags. */
  admission?: "not_submitted" | "accepted" | "pending" | "unknown";
  /** Explicit provider quota proof, usable for fallback only before admission. */
  quotaFailure?: { classification: "quota_exhausted"; resetAt?: string };
  /** Scoped hook reservation, not a native input/turn-start or model receipt. */
  admissionKind?: "current_turn_context";
  /** Dispatch was cancelled before invoking any native writer. */
  notSubmitted?: boolean;
  ok: boolean;
  /** Exact native turn addressed/returned by admission, not task completion. */
  turnId?: string;
  /** Caller-supplied stable operation identity; distinct attempts need distinct IDs. */
  inputId?: string;
  /** Native OpenCode user-message ID, verified separately from caller inputId. */
  nativeInputMessageId?: string;
  error?: string;
  /** The native harness accepted this exact prompt, so callers must not submit it again. */
  admitted?: boolean;
  /** Native input may have been accepted, but its admission receipt is unknown. */
  admissionUnknown?: boolean;
  /** A failed result that crossed the native idempotency boundary and cannot be retried safely. */
  nonRetryable?: boolean;
  /**
   * A local admission guard refused the request before the native writer saw
   * it. The native turn never failed: the request was not submitted, and the
   * binding window reset is the earliest moment a retry can be admitted.
   */
  quotaBlock?: { reason: string; remainingPercent: number | null; resetsAt: number | null };
  /** The native harness admitted the prompt, but its turn-start event is not confirmed yet. */
  pending?: boolean;
}

export interface ControlResult extends SendMessageResult {
  sessionId?: string;
  held?: boolean;
  nativeInterrupt?: "acknowledged" | "not_sent" | "not_attempted_no_known_handoff" | "required_or_reconcile";
}

/**
 * The receipt of one in-place rename.
 *
 * The previous title and the new title are the native ones: the adapter reads
 * the title back from the harness itself, so the receipt proves what the
 * harness really shows instead of what was requested.
 */
export interface SessionRenameOutcome extends ControlResult {
  /** The native title before the rename; null when the session had none. */
  previousTitle?: string | null;
  /** The native title after the rename, as the native readback returned it. */
  title?: string;
}

export interface CompactSessionOptions {
  inputId: string;
  expectedUserMessageId?: string;
}

export interface SessionHistoryInfo {
  source: SessionHistorySource;
  complete: boolean;
  warning?: string;
}

export interface SessionDetails {
  session: AgentSession;
  lineage: SessionLineage;
  children: AgentSession[];
  messages: SessionMessageView[];
  history: SessionHistoryInfo;
}

export interface AgentSession {
  /** Unique identifier within the harness */
  id: string;
  /** Which harness this session belongs to */
  harness: HarnessType;
  /** Current status */
  status: AgentStatus;
  /** Human-readable title or first prompt */
  title: string;
  /** Working directory / project path */
  cwd: string;
  /** Machine the work runs on. "localhost" means the local host of the process. */
  hostId: string;
  /** Directory the session was launched from (cwd is the current effective one). */
  launchCwd?: string;
  /** Last activity timestamp (ISO 8601) */
  lastActivity: string;
  /** Current model being used */
  model?: string;
  /** Whether the agent has an outstanding permission request */
  needsPermission: boolean;
  /** Permission request details if needsPermission is true */
  permissionDetails?: PermissionRequest;
  /** Number of messages in the session */
  messageCount?: number;
  /** Cost / token usage so far (if available) */
  costUsd?: number;
  /** Duration in seconds since session start */
  durationSec?: number;
  /** Preview of the last message in the session (truncated) */
  lastMessage?: string;
  /** Stable short reference (for example z3f9a) derived from harness and native id; presentation layers fill it. */
  shortId?: string;
  /** Harness-specific extra data */
  meta?: Record<string, unknown> & { effectiveSettings?: EffectiveSessionSettings; settingsDecision?: SettingsDecision };
}

export interface PermissionRequest {
  id: string;
  type: string;        // e.g. "tool_use", "bash", "file_write"
  description: string;  // human-readable description of what the agent wants to do
  toolName?: string;
  details?: string;     // full input or command
}

export interface SendMessageOptions extends TaskOptions {
  /** Explicit model for this native turn; do not replace it with older archive metadata. */
  model?: string;
  /** Internal opted-in Stop judge delivery; separate from one-off fleet recovery. */
  automationPurpose?: "autopilot";
  /** Existing regular inbox IDs transferred only at durable hook offer. */
  retainedInboxIds?: string[];
  /** Internal current-turn guard. OpenCode also uses it to suppress the post-admission wake PATCH; it never selects the delivery mode. */
  activeTurnOnly?: boolean;
  /** Exact failed input fence for recovery only; ordinary coordination is unchanged. */
  recoveryBoundary?: {turnId:string;userMessageId:string;completedAt:number};
  /** Exact named-task context resolved before delivery to a shared Hermes home lane. */
  expectedTaskBinding?: { name: string; cwd: string; generation: string };
  images?: MessageImage[];
  /** Server admission time of queued human intent; a later manual stop wins. */
  humanRequestedAt?: number;
  /** Explicit human input may release a manual stop; generated delivery must not. */
  origin?: "human" | "automation";
  /** The message text to send */
  message: string;
  /** If true, queue the message without waiting (fire-and-forget) */
  queue?: boolean;
  /** If true, steer the agent's current direction */
  steer?: boolean;
  /** Start one initial turn in a fresh OpenCode 2.2.4 session; never queue or steer. */
  start?: boolean;
  /** Stable native operation identity for crash-safe delivery reconciliation. */
  inputId?: string;
  /**
   * A persisted UserMessageDelivery job, created before a native CLI dispatch.
   * The MiniMax idle-session CLI route is unavailable without this write-ahead claim.
   */
  durableUserDelivery?: { jobId: string; inputId: string; requestFingerprint: string; harness: string; sessionId: string; targetHostId?: string; mode: "queue" | "steer" | "sync"; actor: { kind: "human" } | { kind: "agent"; principal: "agent-herder-owner-mcp"; senderAssertion: { hostId: string; harness: string; nativeSessionId: string }; senderVerified: false }; minimaxExecPolicy?: { mode: "unset" | "smart" | "full" | "off"; revision: number }; nonce: string; signature: string };
}

/** A browser attachment staged for one exact native session. Images retain
 * the historical wire name because durable delivery already persists them. */
export interface MessageImage { id: string; path: string; fileName: string; mimeType: string; bytes: number; kind?: "image" | "file" }

export interface MessageAdmissionResult {
  /** Technical admission is not model-observed delivery. */
  pending?: boolean;
  state: "not_found" | "admitted" | "failed" | "unknown";
  error?: string;
  /** Original durable native receipt, present when a terminal failure is proven. */
  receipt?: ControlResult;
}

export type CodexServiceTier = "normal" | "fast";

export interface ClaudeCreateSettings {
  effort?: "low" | "medium" | "high" | "xhigh" | "max";
  thinkingBudget?: number;
  permissionMode?: "default" | "plan" | "acceptEdits" | "dontAsk";
}

export interface CreateSessionOptions extends ClaudeCreateSettings, TaskOptions {
  /** Dedicated bounded health recovery worker, never a general chat. */
  healthRecovery?: boolean;
  /** Stable human-readable identity within a harness and canonical CWD. */
  name: string;
  /** Absolute, canonical working directory. */
  cwd: string;
  /** Optional model selected when creating the session. */
  model?: string;
  /** Codex thread tier. Omitted means the normal/default tier for a new thread. */
  serviceTier?: CodexServiceTier;
  /** Enable full native tool access; defaults to true without a mode selection. Use false or a conservative mode for an explicit restriction. */
  fullAccess?: boolean;
  /** Optional native session mode for harnesses that distinguish modes from permissions. */
  mode?: string;
}

export interface ListSessionsOptions {
  /** Bounded interactive discovery; omitted means exhaustive enumeration. */
  limit?: number;
  /** Restrict native discovery to this working directory when supported. */
  cwd?: string;
}

export interface SetPermissionsOptions {
  /** Comma-separated list of allowed tools, e.g. "Read,Edit,Bash" */
  allowedTools?: string;
  /** Permission mode: "default" | "plan" | "autoEdit" | "fullAuto" */
  mode?: string;
}

/** Fresh native permission state for one selected harness session. */
export interface HarnessPermissionState {
  target: { hostId: string; harness: HarnessType; sessionId: string };
  currentMode?: string;
  scope: "session" | "workspace" | "runtime";
  supportedModes?: string[];
  canSetMode: boolean;
  pendingRequests: Array<{
    id: string;
    turnId?: string;
    itemId?: string;
    toolName?: string;
    command?: string;
    reason?: string;
    canRespond?: boolean;
    unsupportedReason?: string;
    nativeMethod?: string;
  }>;
  observedAt: string;
}

/** Raw adapter-owned transcript material for archival, never a display summary. */
export type RawTranscriptExport = {
  bytes: Uint8Array;
  complete: boolean;
  source: {
    kind: "native-file" | "native-api" | "observed-acp-events" | "observed-cli-output" | "observed-gateway-messages";
    location: string;
    format: "jsonl" | "json" | "text" | "unknown";
  };
  timestampCoverage: "native" | "partial" | "none";
  limitations?: string[];
};

/** Evidence describing whether the latest native session enumeration was exhaustive. */
export interface SessionSnapshotReceipt {
  exhaustive: boolean;
  observedAt: string;
  source: string;
  reason?: string;
}

export interface HarnessAdapter {
  readCompletionState?(id: string): Promise<import("../session-completion.js").CodexTurnState | null>;
  /** Harness type identifier */
  readonly type: HarnessType;
  /** Human-readable name */
  readonly name: string;
  /** Validate a model that the transport can apply atomically on the next turn. */
  validateTurnModel?(model: string): Promise<void>;
  /** Native controls exposed by this transport. */
  readonly controlCapabilities?: Partial<HarnessCapabilities>;
  /** Runtime dispatch/delivery capabilities declared by the adapter file. */
  readonly runtimeCapabilities?: import("./harness-runtime.js").HarnessRuntimeCapabilities;
  /** Provider-specific browser features; shared base does not imply equal sites. */
  readonly browserFeatures?: {
    nativeConversationIds: boolean;
    queueAfterGeneration: boolean;
    chatCreation: boolean;
    accountArchiveViaCdp: boolean;
  };
  /** If true, background discovery must not start a new child transport. */
  readonly lazyStart?: boolean;
  /** If true, listSessions() is read-only and safe while the transport sleeps. */
  readonly lazyDiscovery?: boolean;
  /** Exact reads can attach to an existing owner without starting/resuming a runtime. */
  readonly nativeReadWithoutActivation?: boolean;
  /** Whether this adapter currently owns or is attached to a live transport. */
  isReady?(): boolean;
  /** Native current-turn admission with no idle/start fallback. */
  sendActiveMessage?(id: string, options: SendMessageOptions): Promise<ControlResult>;
  /** Read exact live native turn/user-loop identity without load/start/resume. */
  getCoordinationActiveTurnId?(id: string): Promise<string | null>;
  /** Pure receipt lookup for coordination; must never load/resume a native session. */
  getCoordinationMessageAdmission?(id: string, inputId: string): Promise<MessageAdmissionResult>;

  /** Effective execution profile for request-bound health jobs, when exposed. */
  getExecutionProfile?(): Record<string, string>;

  /** Native harness event stream when available. Returns an unsubscribe function. */
  subscribeEvents?(handler: (event: HarnessEvent) => void): () => void;

  /** Initialize the adapter (check connectivity, etc.) */
  init(): Promise<void>;

  /** List all agent sessions */
  listSessions(options?: ListSessionsOptions): Promise<AgentSession[]>;

  /** Read the native active set without scanning historical sessions, when available. */
  listActiveSessions?(): Promise<AgentSession[]>;
  /** Drop the adapter's cached history for one session: the next history
   * read re-fetches it. Used when a completed remote turn is known to have
   * changed the conversation, so a cached fingerprint cannot go stale. */
  invalidateHistory?(sessionId: string): Promise<void>;

  /** Completeness evidence for the most recent listSessions() call, when supported. */
  getSessionSnapshotReceipt?(): SessionSnapshotReceipt;

  /** Find exact named sessions without forcing a full historical discovery, when supported. */
  findNamedSessions?(name: string, cwd: string): Promise<AgentSession[]>;

  /** Get detailed info about a specific session */
  getSession(id: string, options?: { includeMetrics?: boolean }): Promise<AgentSession | null>;

  /** Exact native workspace projection, when the harness owns a stronger read than its generic cwd. */
  getNativeWorkspaceDirectory?(id: string): Promise<{ hostId: string; harness: string; sessionId: string; cwd: string } | null>;

  /** Read exact native permission state without starting or resuming a session. */
  getPermissionState?(sessionId: string): Promise<HarnessPermissionState | null>;

  /** Create a new named native session when supported by the harness. */
  createSession?(options: CreateSessionOptions): Promise<AgentSession>;

  /**
   * Rename one existing native session in place.
   *
   * The native title of the same session changes. No session is created, no
   * model turn is started and no active turn is interrupted: a harness that
   * has no native rename channel does not implement this method at all, so an
   * unsupported rename is never reported as a success.
   */
  renameSession?(id: string, options: { title: string }): Promise<SessionRenameOutcome>;

  /** Find the native parent session, when the transport exposes lineage. */
  getParent?(id: string): Promise<AgentSession | null>;

  /** List native child sessions, when the transport exposes lineage. */
  listChildren?(id: string): Promise<AgentSession[]>;

  /** Send a message to an agent session */
  sendMessage(id: string, options: SendMessageOptions): Promise<SendMessageResult>;

  /** Reconcile one stable send operation against native events or transcript state. */
  getMessageAdmission?(id: string, inputId: string, cwd?: string): Promise<MessageAdmissionResult>;

  /** Abort / stop a running session */
  /** Legacy alias retained for callers that still mean terminate. */
  stopSession(id: string, inputId?: string): Promise<ControlResult>;

  /** Cancel the active turn while keeping the native session resumable. */
  cancelTurn?(id: string, inputId?: string): Promise<ControlResult>;

  /** Release this adapter's live transport without terminating the native session. */
  detach?(id: string): Promise<ControlResult>;

  /** Terminate the native session or its owning process. */
  terminate?(id: string): Promise<ControlResult>;

  /** Archive a completed native session while preserving its history. */
  archiveSession?(id: string): Promise<ControlResult>;

  /**
   * Restore an archived native session so a blocked recovery can resume it again.
   *
   * Archiving is reversible: the native store keeps the thread and its rollout.
   * A recovery that refuses an archived thread can therefore repair the cause
   * itself instead of escalating an alarm the operator cannot act on.
   */
  unarchiveSession?(id: string): Promise<ControlResult>;

  /** Compact native model context in place; never send a task prompt or replace the session. */
  compactSession?(id: string, options: CompactSessionOptions): Promise<ControlResult>;

  /** Reconnect/resume a failed transport and optionally recover with a prompt. */
  recover?(id: string, message?: string, signal?: AbortSignal): Promise<ControlResult>;

  /** Fork a native session, preserving a lineage edge for the caller. */
  forkSession?(id: string, message?: string): Promise<ControlResult>;

  /** Respond to a pending permission request */
  respondPermission(
    sessionId: string,
    permissionId: string,
    response: "allow" | "deny",
    remember?: boolean
  ): Promise<{ ok: boolean; error?: string }>;

  /** Set permissions for a session */
  setPermissions(sessionId: string, options: SetPermissionsOptions): Promise<{ ok: boolean; error?: string }>;

  /** Exact native session tier; unknown is never inferred as Normal. */
  getSessionSettings?(sessionId: string): Promise<NativeSessionSettings>;
  getServiceTier?(sessionId: string): Promise<SessionServiceTierState>;
  /** Change subsequent-turn tier only, preserving model and current work. */
  setServiceTier?(sessionId: string, tier: "normal" | "fast"): Promise<SessionServiceTierResult>;

  /** Change the model used by a session or globally for this harness */
  changeModel?(sessionId: string, model: string): Promise<ControlResult>;

  /** Persist the session's native pinned state when the harness exposes one. */
  setSessionPinned?(sessionId: string, pinned: boolean): Promise<ControlResult>;

  /** Get the full transcript of a session for summarization */
  getTranscript?(id: string): Promise<string | null>;

  /** Export adapter-owned source material for the canonical archive. */
  getRawTranscript?(id: string, signal?: AbortSignal): Promise<RawTranscriptExport | null>;
  /** Newest-first native items or chronological rollout events. nextCursor always selects older history. */
  getCodexHistoryPage?(id: string, limit: number, cursor?: string): Promise<CodexHistoryPage | null>;

  /** Get structured recent messages from the adapter-owned transport, when available. */
  getSessionMessages?(id: string, limit?: number): Promise<SessionMessageView[] | null>;

  /** Read a native owner-store page with explicit completeness; null means unavailable. */
  getSessionMessagesPage?(id: string, limit?: number): Promise<SessionMessageHistoryPage | null>;

  /** Get the earliest user-authored message without relying on a bounded transcript tail. */
  getFirstUserMessage?(id: string): Promise<SessionMessageView | null>;

  /** Bounded latest-tail input→result linkage proof from the native harness. */
  getNativeMessageLinkage?(id: string): Promise<{
    latestUserId?: string;
    finalAssistantId?: string;
    finalAssistantNativeParentMessageId?: string;
  } | null>;

  /** Resume a session through its owning transport, when supported. */
  resumeSession?(id: string): Promise<{
    ok: boolean;
    error?: string;
    /** A refusal that was never submitted to the native harness. */
    notSubmitted?: boolean;
    /** The failure must not be replayed. */
    nonRetryable?: boolean;
    admitted?: boolean;
    /**
     * A local admission guard refused the request before the native writer
     * saw it. The native turn never failed, and the binding window reset is
     * the earliest moment a retry can be admitted.
     */
    quotaBlock?: { reason: string; remainingPercent: number | null; resetsAt: number | null };
  }>;

  /** List available models for this harness */
  readModelCatalog?(signal: AbortSignal, forceRefresh?: boolean): Promise<import("../model-catalog/parsers.js").ModelObservation>;
  listModels?(): Promise<string[]>;
}

const CONTROL_KEYS: Array<keyof HarnessCapabilities> = [
  "cancelTurn",
  "detach",
  "resume",
  "terminate",
  "recover",
  "fork",
  "modelSwitch",
  "subagents",
  "events",
];

/** Machine identity of the process that owns a locally created session. */
export function localSessionHostId(): string {
  return hostname();
}

/** Native session view before the owning host attaches its machine identity. */
export type AgentSessionInit = Omit<AgentSession, "hostId"> & { hostId?: string };

/**
 * Attach the mandatory work-host identity to a native session view.
 * The owning process is the default; only an explicit owner may name another machine.
 */
export function createAgentSession(input: AgentSessionInit): AgentSession {
  const hostId = input.hostId?.trim() || localSessionHostId();
  return { ...input, hostId, ...(input.launchCwd === undefined ? { launchCwd: input.cwd } : {}) };
}

/** Resolve the effective transport capabilities for API/UI feature gating. */
export function getHarnessCapabilities(adapter: HarnessAdapter): HarnessCapabilities {
  const capabilities = Object.fromEntries(CONTROL_KEYS.map((key) => [
    key,
    adapter.controlCapabilities && key in adapter.controlCapabilities
      ? adapter.controlCapabilities[key] === true
      : (key === "resume" && typeof adapter.resumeSession === "function") ||
        (key === "modelSwitch" && typeof adapter.changeModel === "function") ||
        (key === "fork" && typeof adapter.forkSession === "function") ||
        (key === "recover" && typeof adapter.recover === "function") ||
        (key === "cancelTurn" && typeof adapter.cancelTurn === "function") ||
        (key === "detach" && typeof adapter.detach === "function") ||
        (key === "terminate" && (typeof adapter.terminate === "function" || typeof adapter.stopSession === "function")),
  ])) as unknown as HarnessCapabilities;
  if (adapter.controlCapabilities?.imageInput) capabilities.imageInput = true;
  if (adapter.controlCapabilities?.stableInputIdRequired) capabilities.stableInputIdRequired = true;
  if (adapter.controlCapabilities?.fileInput) capabilities.fileInput = true;
  if (adapter.controlCapabilities?.steer) capabilities.steer = true;
  if (adapter.controlCapabilities?.projects) capabilities.projects = true;
  return capabilities;
}
