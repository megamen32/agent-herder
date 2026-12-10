import { fileURLToPath } from "node:url";
import { MAX_NATIVE_TRANSCRIPT_SNAPSHOT_BYTES, projectCodexRolloutPage } from "../integrator-transcript.js";
import { HarnessAdapter, AgentSession, ControlResult, RawTranscriptExport, SendMessageOptions, SetPermissionsOptions, SessionMessagePart, SessionMessageView, SessionSnapshotReceipt, localSessionHostId } from "../types/index.js";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { createReadStream, existsSync, realpathSync } from "node:fs";
import { createInterface } from "node:readline";
import { open, readFile, readdir, readlink, realpath, stat, writeFile } from "node:fs/promises";
import { basename, join, relative, isAbsolute } from "node:path";
import { homedir } from "node:os";
import { spawnDetachedWorkload } from "../workload-launcher.js";
import { assertCodexQuota, CodexQuotaBlockedError, type QuotaReader } from "../codex-quota-guard.js";
import { readCodexUsage } from "../web/quota-lens.js";
import { getHumanStopStore } from "../human-stop-store.js";

const execFileAsync = promisify(execFile);

interface CodexSessionIndexEntry {
  id: string;
  thread_name?: string;
  updated_at?: string;
}

export interface CodexAutomationStop {
  id: string;
  at: string;
  reason: "interrupted";
  turnId?: string;
}

export interface CodexNativeAutomationMetadata {
  automationStop?: CodexAutomationStop;
}

export interface CodexNativeLineage {
  available: boolean;
  parentThreadId?: string;
  childThreadIds: string[];
}

interface CodexSessionState {
  title?: string;
  cwd?: string;
  filePath: string;
  lastMessage?: string;
  model?: string;
  parentThreadId?: string;
  threadSource?: string;
  agentRole?: string;
  pinned?: boolean;
  status?: "running" | "idle";
  automationStop?: CodexAutomationStop;
  updatedAtMs: number;
}

interface CodexTranscriptItem {
  type?: string;
  timestamp?: string | number;
  payload?: {
    type?: string;
    id?: string;
    role?: string;
    phase?: string;
    internal_chat_message_metadata_passthrough?: { turn_id?: string };
    model?: string;
    turn_id?: string;
    reason?: string;
    completed_at?: string | number;
    content?: Array<{ type?: string; text?: string; image_url?: string }>;
  };
}

interface CodexRolloutTail {
  lastMessage?: string;
  model?: string;
  status?: "running" | "idle";
  automationStop?: CodexAutomationStop;
  updatedAtMs: number;
}

function rolloutIsoTimestamp(value: unknown): string | undefined {
  if (typeof value === "string") {
    const milliseconds = Date.parse(value);
    return Number.isFinite(milliseconds) ? new Date(milliseconds).toISOString() : undefined;
  }
  if (typeof value === "number" && Number.isFinite(value) && value > 0) {
    const milliseconds = value < 1_000_000_000_000 ? value * 1_000 : value;
    const parsed = new Date(milliseconds);
    return Number.isFinite(parsed.getTime()) ? parsed.toISOString() : undefined;
  }
  return undefined;
}

function nativeAutomationMetadataFromLines(lines: string[]): CodexNativeAutomationMetadata {
  let automationStop: CodexAutomationStop | undefined;
  for (const line of lines) {
    try {
      const item = JSON.parse(line) as CodexTranscriptItem;
      const payload = item.payload;
      if (!payload) continue;
      if (!automationStop && item.type === "event_msg" && payload.type === "turn_aborted" && payload.reason === "interrupted") {
        const at = rolloutIsoTimestamp(item.timestamp) || rolloutIsoTimestamp(payload.completed_at);
        const turnId = typeof payload.turn_id === "string" && payload.turn_id ? payload.turn_id : undefined;
        if (at && turnId) {
          automationStop = {
            id: turnId,
            at,
            reason: "interrupted",
            turnId,
          };
        }
      }
      if (automationStop) break;
    } catch {
      // Ignore partial trailing records and malformed historical lines.
    }
  }
  return automationStop ? { automationStop } : {};
}

function mapCodexMessage(id: string, item: CodexTranscriptItem & { timestamp?: string }, recordOffset: number, contextTurnId?: string): SessionMessageView | null {
  if (item.type !== "response_item" || item.payload?.type !== "message") return mapCodexActivity(id, item, recordOffset, contextTurnId);
  if (item.payload.role !== "user" && item.payload.role !== "assistant") return null;
  const parts = (item.payload.content || [])
    .filter((part) => part.type === "input_text" || part.type === "output_text")
    .map((part) => ({ type: "text" as const, text: part.text || "" }))
    .filter((part) => part.text.trim().length > 0);
  const messageText = parts.map((part) => part.text).join("\n").trim();
  const imageParts = (item.payload.content || []).filter(part => part.type === "input_image" && typeof part.image_url === "string" && part.image_url.length < 8 * 1024 * 1024 && /^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/=]+$/.test(part.image_url)).map(part => ({ type: "image" as const, imageUrl: part.image_url, fileName: "Изображение" }));
  if (!messageText && !imageParts.length) return null;
  const turnId = item.payload.internal_chat_message_metadata_passthrough?.turn_id || item.payload.turn_id || contextTurnId;
  return {
    id: item.payload.id || `${id}:record:${recordOffset}`,
    role: item.payload.role,
    ...(turnId ? { turnId } : {}),
    ...(item.payload.phase ? { phase: item.payload.phase } : {}),
    timestamp: item.timestamp,
    text: messageText,
    parts: [...parts, ...imageParts],
  };
}

/** Read only public persisted summaries and activity, never reasoning raw/encrypted content. */
function mapCodexActivity(id: string, record: CodexTranscriptItem & {timestamp?: string}, offset: number, contextTurnId?: string): SessionMessageView | null {
  const payload = record.payload as Record<string, unknown> | undefined;
  if (!payload) return null;
  const nativeEvent = record.type === "event_msg" && ["item_started", "item_completed"].includes(String(payload.type));
  const item = nativeEvent ? payload.item as Record<string, unknown> | undefined : record.type === "response_item" ? payload : undefined;
  if (!item || typeof item !== "object") return null;
  const type = item.type;
  const parts: SessionMessagePart[] = [];
  const summary = (value: unknown): string => typeof value === "string" ? value : Array.isArray(value) ? value.map(entry => typeof entry === "string" ? entry : entry && typeof entry === "object" && typeof entry.text === "string" ? entry.text : "").filter(Boolean).join("\n") : "";
  const output = (value: unknown): string => typeof value === "string" ? value : summary(value) || (value === undefined ? "" : JSON.stringify(value));
  if (type === "reasoning" || type === "Reasoning") {
    const text = summary(nativeEvent ? item.summary_text : item.summary);
    // Empty public native Reasoning events still prove activity, not its hidden contents.
    if (!text && !nativeEvent) return null;
    parts.push({type: "thinking", ...(text ? {text} : {})});
  } else if (type === "function_call" || type === "custom_tool_call") {
    parts.push({type: "tool_call", name: typeof item.name === "string" ? item.name : "tool", input: item.arguments ?? item.input});
  } else if (type === "function_call_output" || type === "custom_tool_call_output") {
    const text = output(item.output);
    if (!text) return null;
    parts.push({type: "tool_result", output: text});
  } else if (type === "CommandExecution") {
    parts.push({type: "tool_call", name: "command", input: {command: item.command, cwd: item.cwd}});
    if (payload.type === "item_completed") parts.push({type: "tool_result", name: "command", output: output(item.aggregated_output), error: typeof item.exit_code === "number" && item.exit_code !== 0 || item.status === "failed"});
  } else if (type === "McpToolCall" || type === "DynamicToolCall") {
    const name = [item.server, item.tool ?? item.name].filter(value => typeof value === "string").join("/") || "tool";
    parts.push({type: "tool_call", name, input: item.arguments});
    if (payload.type === "item_completed") parts.push({type: "tool_result", name, output: output(item.result ?? item.error), error: item.status === "failed" || Boolean(item.error)});
  } else if (type === "SubAgentActivity") {
    parts.push({type: "tool_call", name: "subagent", input: {kind: item.kind, agentThreadId: item.agent_thread_id, agentPath: item.agent_path, ...(item.model ? {model: item.model} : {}), ...(item.reasoning_effort ? {reasoningEffort: item.reasoning_effort} : {})}});
  } else return null;
  const metadata = item.internal_chat_message_metadata_passthrough as {turn_id?: string} | undefined;
  const turnId = metadata?.turn_id || (typeof payload.turn_id === "string" ? payload.turn_id : undefined) || contextTurnId;
  return {id: typeof item.call_id === "string" ? item.call_id : typeof item.id === "string" ? item.id : `${id}:record:${offset}`, role: "assistant", ...(turnId ? {turnId} : {}), timestamp: record.timestamp, parts};
}

function appendCodexMessage(messages: Map<string, SessionMessageView>, message: SessionMessageView): void {
  const previous = messages.get(message.id);
  if (previous?.parts.some(part => part.type === "tool_call") && message.parts.every(part => part.type === "tool_result")) {
    const name = previous.parts.find(part => part.type === "tool_call")?.name;
    messages.set(message.id, {...previous, parts: [...previous.parts.filter(part => part.type !== "tool_result"), ...message.parts.map(part => ({...part, name: part.name || name}))]});
  } else messages.set(message.id, message);
}

/** Activity must not consume the dialogue budget; retain order inside the already-read tail. */
function tailCodexMessages(messages: SessionMessageView[], limit: number): SessionMessageView[] {
  const retained = new Set<string>();
  let dialogue = 0;
  let activity = 0;
  for (let index = messages.length - 1; index >= 0; index--) {
    const message = messages[index];
    if (message.parts.some(part => part.type === "text" || part.type === "image")) {
      if (dialogue++ < limit) retained.add(message.id);
    } else if (activity++ < limit) retained.add(message.id);
    if (dialogue >= limit && activity >= limit) break;
  }
  return messages.filter(message => retained.has(message.id));
}

/**
 * Codex CLI adapter backed by Codex's current JSONL session index.
 *
 * session_index.jsonl contains IDs accepted by `codex exec resume`; dated
 * rollout JSONL files supply the original working directory and transcript.
 */
export class CodexAdapter implements HarnessAdapter {
  readonly type = "codex" as const;
  readonly name = "Codex CLI";

  private codexBin: string;
  private readonly quotaReader?: QuotaReader;
  private codexDir: string;
  private sessionStatesCache?: Map<string, CodexSessionState>;
  private sessionStatesCachedAt = 0;
  private sessionStatesRefresh?: Promise<Map<string, CodexSessionState>>;
  private sessionSnapshotReceipt: SessionSnapshotReceipt = {
    exhaustive: false,
    observedAt: new Date(0).toISOString(),
    source: "codex-state-index",
    reason: "not_observed",
  };

  constructor(config: { codexBin?: string; codexDir?: string; quotaReader?: QuotaReader } = {}) {
    this.quotaReader = config.quotaReader;
    this.codexBin = config.codexBin || process.env.CODEX_BIN || "codex";
    this.codexDir = config.codexDir || process.env.CODEX_DATA_DIR || join(homedir(), ".codex");
  }

  async init(): Promise<void> {
    try {
      await execFileAsync(this.codexBin, ["--version"], { timeout: 10000 });
    } catch {
      throw new Error(`'${this.codexBin}' not found or not executable. Make sure Codex CLI is installed.`);
    }
  }

  async listSessions(): Promise<AgentSession[]> {
    const [indexSnapshot, sessionStates, runningPids, openRolloutPaths] = await Promise.all([
      this.readSessionIndex(),
      this.getSessionStates(),
      this.getRunningCodexPids(),
      this.getOpenCodexRolloutPaths(),
    ]);
    const index = indexSnapshot.entries;
    this.sessionSnapshotReceipt = {
      exhaustive: indexSnapshot.exhaustive,
      observedAt: new Date().toISOString(),
      source: "codex-state-index",
      ...(indexSnapshot.exhaustive ? {} : { reason: "session_index_unavailable" }),
    };
    const sessions = index.map((entry) => {
      const state = sessionStates.get(entry.id);
      const persistedStatus = this.reconcilePersistedStatus(state, openRolloutPaths);
      return {
        id: entry.id,
        harness: "codex" as const,
        status: persistedStatus ?? (runningPids.has(entry.id) ? "running" as const : "stopped" as const),
        title: entry.thread_name || "Untitled session",
        cwd: state?.cwd || process.cwd(),
        hostId: localSessionHostId(),
        lastActivity: entry.updated_at || new Date(0).toISOString(),
        model: state?.model,
        needsPermission: false,
        lastMessage: state?.lastMessage,
        meta: {
          sessionIndexPath: join(this.codexDir, "session_index.jsonl"),
          sessionFilePath: state?.filePath,
          ...(state?.parentThreadId ? { parentThreadId: state.parentThreadId } : {}),
          ...(state?.threadSource ? { threadSource: state.threadSource } : {}),
          ...(state?.agentRole ? { agentRole: state.agentRole } : {}),
          ...(state?.automationStop ? { automationStop: state.automationStop } : {}),
          pinned: state?.pinned ?? false,
        },
      };
    });

    sessions.sort((a, b) => new Date(b.lastActivity).getTime() - new Date(a.lastActivity).getTime());
    return sessions;
  }

  getSessionSnapshotReceipt(): SessionSnapshotReceipt {
    return { ...this.sessionSnapshotReceipt };
  }

  async getSession(id: string, options: { includeMetrics?: boolean } = {}): Promise<AgentSession | null> {
    if (options.includeMetrics === false) return this.getSessionObservation(id);
    const all = await this.listSessions();
    const session = all.find((candidate) => candidate.id === id) || null;
    if (!session) return null;
    const state = this.sessionStatesCache?.get(id);
    if (!state?.filePath) return session;
    const metrics = await this.readSessionMetrics(state.filePath);
    return {
      ...session,
      model: metrics.model || session.model,
      messageCount: metrics.messageCount,
      durationSec: metrics.durationSec,
      meta: {
        ...session.meta,
        ...(metrics.totalTokens !== undefined ? { total_tokens: metrics.totalTokens } : {}),
        ...(metrics.inputTokens !== undefined ? { input_tokens: metrics.inputTokens } : {}),
        ...(metrics.outputTokens !== undefined ? { output_tokens: metrics.outputTokens } : {}),
        ...(metrics.cachedInputTokens !== undefined ? { cached_input_tokens: metrics.cachedInputTokens } : {}),
      },
    };
  }

  async getNativeSessionMetadata(): Promise<Map<string, Pick<CodexSessionState, "parentThreadId" | "threadSource" | "agentRole" | "status" | "pinned" | "automationStop">>> {
    const [states, openRolloutPaths] = await Promise.all([
      this.getSessionStates(),
      this.getOpenCodexRolloutPaths(),
    ]);
    return new Map([...states.entries()].map(([id, state]) => [id, {
      parentThreadId: state.parentThreadId,
      threadSource: state.threadSource,
      agentRole: state.agentRole,
      status: this.reconcilePersistedStatus(state, openRolloutPaths),
      pinned: state.pinned,
      automationStop: state.automationStop,
    }]));
  }

  /** Optional stable index fields for an authoritative bounded native page.
   * Never scan unrelated rollouts, inspect writers, or infer persisted status.
   * Automation/STOP and full enumeration retain their existing observation path.
   */
  async getNativeSessionMetadataForIds(ids: readonly string[]): Promise<{ available: boolean; metadata: Map<string, Pick<CodexSessionState, "parentThreadId" | "threadSource" | "agentRole" | "status" | "pinned" | "automationStop">> }> {
    if (ids.length > 100 || ids.some(id => typeof id !== "string" || !id || id.length > 512 || /[\x00-\x1f\x7f]/.test(id))) {
      throw new Error("Bounded native metadata IDs must contain at most 100 valid IDs");
    }
    const result = new Map<string, Pick<CodexSessionState, "parentThreadId" | "threadSource" | "agentRole" | "status" | "pinned" | "automationStop">>();
    const selected = [...new Set(ids)];
    const databasePath = join(this.codexDir, "state_5.sqlite");
    if (!selected.length) return { available: true, metadata: result };
    let db: import("node:sqlite").DatabaseSync | undefined;
    try {
      if (!existsSync(databasePath)) return { available: false, metadata: result };
      const { DatabaseSync } = await import("node:sqlite");
      db = new DatabaseSync(databasePath, { readOnly: true });
      db.exec("pragma busy_timeout=100");
      const columns = new Set((db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>).map(row => row.name));
      if (!columns.has("id")) return { available: false, metadata: result };
      const optional = (column: string) => columns.has(column) ? column : `null as ${column}`;
      const placeholders = selected.map(() => "?").join(",");
      const rows = db.prepare(`select id, ${optional("thread_source")}, ${optional("agent_role")}, ${optional("is_pinned")} from threads where id in (${placeholders}) limit ?`)
        .all(...selected, selected.length) as Array<{ id: string; thread_source?: unknown; agent_role?: unknown; is_pinned?: unknown }>;
      const edgeColumns = new Set((db.prepare("pragma table_info(thread_spawn_edges)").all() as Array<{ name?: string }>).map(row => row.name));
      const parents = new Map<string, string>();
      if (edgeColumns.has("child_thread_id") && edgeColumns.has("parent_thread_id")) {
        const edges = db.prepare(`select child_thread_id, parent_thread_id from thread_spawn_edges where child_thread_id in (${placeholders}) limit ?`)
          .all(...selected, selected.length) as Array<{ child_thread_id?: unknown; parent_thread_id?: unknown }>;
        for (const edge of edges) {
          if (typeof edge.child_thread_id === "string" && typeof edge.parent_thread_id === "string" && edge.parent_thread_id !== edge.child_thread_id) parents.set(edge.child_thread_id, edge.parent_thread_id);
        }
      }
      for (const row of rows) {
        result.set(row.id, {
          ...(parents.has(row.id) ? { parentThreadId: parents.get(row.id) } : {}),
          ...(typeof row.thread_source === "string" ? { threadSource: row.thread_source } : {}),
          ...(typeof row.agent_role === "string" ? { agentRole: row.agent_role } : {}),
          ...(typeof row.is_pinned === "number" ? { pinned: row.is_pinned === 1 } : {}),
        });
      }
      return { available: true, metadata: result };
    } catch {
      // Optional enrichment cannot invalidate an already observed native page.
      // No stale cache/global scan substitutes for an unreadable index.
      return { available: false, metadata: new Map() };
    } finally { db?.close(); }
  }

  /** Read exact Codex lineage edges, falling back only to native session headers. */
  async getNativeLineageForId(id: string, options: { includeHeaderChildren?: boolean } = {}): Promise<CodexNativeLineage> {
    if (typeof id !== "string" || !id || id.length > 512 || /[\x00-\x1f\x7f]/.test(id)) {
      throw new Error("Invalid native Codex thread ID");
    }
    const databasePath = join(this.codexDir, "state_5.sqlite");
    if (existsSync(databasePath)) {
      let db: import("node:sqlite").DatabaseSync | undefined;
      try {
        const { DatabaseSync } = await import("node:sqlite");
        db = new DatabaseSync(databasePath, { readOnly: true });
        db.exec("pragma busy_timeout=100");
        const columns = new Set((db.prepare("pragma table_info(thread_spawn_edges)").all() as Array<{ name?: string }>).map(row => row.name));
        if (columns.has("child_thread_id") && columns.has("parent_thread_id")) {
          const threadColumns = new Set((db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>).map(row => row.name));
          const indexedTarget = threadColumns.has("id")
            && Boolean(db.prepare("select 1 as found from threads where id = ? limit 1").get(id));
          if (indexedTarget) {
          const parent = db.prepare("select parent_thread_id from thread_spawn_edges where child_thread_id = ? limit 1")
            .get(id) as { parent_thread_id?: unknown } | undefined;
          const children = db.prepare("select child_thread_id from thread_spawn_edges where parent_thread_id = ?")
            .all(id) as Array<{ child_thread_id?: unknown }>;
          let parentThreadId = typeof parent?.parent_thread_id === "string" && parent.parent_thread_id !== id
            ? parent.parent_thread_id
            : undefined;
          const childThreadIds = new Set(children
            .map(row => row.child_thread_id)
            .filter((childId): childId is string => typeof childId === "string" && childId !== id && childId.length <= 512 && !/[\x00-\x1f\x7f]/.test(childId)));
          if (threadColumns.has("id") && threadColumns.has("rollout_path")) {
            if (!parentThreadId) {
              const own = db.prepare("select rollout_path from threads where id = ? limit 1").get(id) as { rollout_path?: unknown } | undefined;
              if (typeof own?.rollout_path !== "string" || !own.rollout_path || !existsSync(own.rollout_path))
                return { available: false, childThreadIds: [] };
              const header = await this.readSessionHeader(own.rollout_path).catch(() => "");
              if (!header || this.getHeaderSessionId(header) !== id) return { available: false, childThreadIds: [] };
              const headerParent = this.extractLineage(header).parentThreadId;
              if (headerParent === id) return { available: false, childThreadIds: [] };
              if (headerParent) parentThreadId = headerParent;
            }
            // Some native indexes contain the thread but not its spawn edge.
            // Inspect only rows explicitly indexed as subagents (or all
            // unlinked rows when that index column is absent), and trust the
            // relation only when the exact native session header confirms it.
            // Header-only children need an explicit native subagent index. Do
            // not turn an older schema without that discriminator into a scan
            // of every rollout file. The app-server RPC remains the complete
            // source on current Codex versions; this is a bounded legacy join.
            if (options.includeHeaderChildren && threadColumns.has("thread_source")) {
              const orderByRecent = threadColumns.has("updated_at_ms") ? "order by t.updated_at_ms desc" : "";
              const candidates = db.prepare(`
                select t.id, t.rollout_path from threads t
                left join thread_spawn_edges e on e.child_thread_id = t.id
                where t.thread_source = 'subagent' and e.child_thread_id is null
                  and t.id <> ? and t.rollout_path is not null
                ${orderByRecent} limit 257
              `).all(id) as Array<{ id?: unknown; rollout_path?: unknown }>;
              // A full candidate page is not proof that the omitted tail is
              // unrelated. Refuse an incomplete fallback instead of claiming
              // a complete, empty descendant list.
              if (candidates.length > 256) return { available: false, childThreadIds: [] };
              for (const candidate of candidates) {
                if (typeof candidate.id !== "string" || candidate.id === id || typeof candidate.rollout_path !== "string" || !candidate.rollout_path || !existsSync(candidate.rollout_path)) {
                  return { available: false, childThreadIds: [] };
                }
                const header = await this.readSessionHeader(candidate.rollout_path).catch(() => "");
                if (!header || this.getHeaderSessionId(header) !== candidate.id) return { available: false, childThreadIds: [] };
                const headerParent = this.extractLineage(header).parentThreadId;
                if (headerParent === id) childThreadIds.add(candidate.id);
              }
            }
          }
          return { available: true, ...(parentThreadId ? { parentThreadId } : {}), childThreadIds: [...childThreadIds].sort() };
          }
        }
      } catch {
        // Older or unavailable state databases fall through to exact native headers.
      } finally {
        db?.close();
      }
    }
    const states = await this.getSessionStates();
    const target = states.get(id);
    if (!target) return { available: false, childThreadIds: [] };
    const parentThreadId = target.parentThreadId;
    const childThreadIds = [...states.entries()]
      .filter(([, state]) => state.parentThreadId === id)
      .map(([childId]) => childId)
      .filter(childId => childId !== id)
      .sort();
    return { available: true, ...(parentThreadId && parentThreadId !== id ? { parentThreadId } : {}), childThreadIds };
  }

  /** A bounded candidate page for allocated threads omitted by persistent
   * thread/list. These index IDs require fresh native metadata verification;
   * has_user_event=0 is never proof of readable or empty history.
   */
  async getNativeUnmaterializedThreadIds(limit: number): Promise<{ available: boolean; ids: string[]; limited: boolean }> {
    if (!Number.isInteger(limit) || limit < 1 || limit > 100) throw new Error("Bounded native candidate page requires limit 1..100");
    let db: import("node:sqlite").DatabaseSync | undefined;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      db = new DatabaseSync(join(this.codexDir, "state_5.sqlite"), { readOnly: true });
      db.exec("pragma busy_timeout=100");
      const columns = new Set((db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>).map(row => row.name));
      if (!["id", "has_user_event", "archived", "updated_at"].every(column => columns.has(column))) return { available: false, ids: [], limited: false };
      const rows = db.prepare("select id from threads where has_user_event = 0 and archived = 0 order by updated_at desc, id desc limit ?")
        .all(limit + 1) as Array<{ id?: unknown }>;
      if (rows.some(row => typeof row.id !== "string" || !row.id || row.id.length > 512 || /[\x00-\x1f\x7f]/.test(row.id))) return { available: false, ids: [], limited: false };
      return { available: true, ids: rows.slice(0, limit).map(row => row.id as string), limited: rows.length > limit };
    } catch {
      return { available: false, ids: [], limited: false };
    } finally { db?.close(); }
  }

  async getNativeAutomationMetadata(id: string): Promise<CodexNativeAutomationMetadata> {
    const session = await this.getSessionObservation(id);
    const automationStop = session?.meta?.automationStop as CodexAutomationStop | undefined;
    return automationStop ? { automationStop } : {};
  }

  private async exactRolloutState(id: string): Promise<CodexSessionState | null> {
    const databaseAvailable = existsSync(join(this.codexDir, "state_5.sqlite"));
    let state = await this.readSessionStateFromDatabase(id);
    if (!state && !databaseAvailable) {
      state = this.sessionStatesCache?.get(id) ?? null;
      if (!state) {
        // Legacy installations have no native path index. Inspect only rollout
        // filenames for this ID, never parse the entire session corpus.
        const paths = await this.findJsonlFiles(join(this.codexDir, "sessions"));
        for (const path of paths.filter(path => basename(path).includes(id))) {
          let header = await this.readSessionHeader(path);
          if (!header.includes("\n") && !this.getHeaderSessionId(header)) {
            const stream = createReadStream(path, { encoding: "utf8" });
            try {
              for await (const line of createInterface({ input: stream, crlfDelay: Infinity })) { header = line; break; }
            } finally { stream.destroy(); }
          }
          if (this.getHeaderSessionId(header) !== id) continue;
          state = { filePath: path, cwd: this.getHeaderString(header, "cwd"), model: this.extractLatestTurnModel(header), ...this.extractLineage(header), updatedAtMs: 0 };
          break;
        }
      }
    }
    return state;
  }

  /** Archiving may move a rollout between the index lookup and the open. */
  private async withExactRollout<T>(id: string, read: (state: CodexSessionState) => Promise<T>): Promise<T | null> {
    const state = await this.exactRolloutState(id);
    if (!state) return null;
    try {
      return await read(state);
    } catch (error) {
      if (!isFileNotFound(error)) throw error;
      const current = await this.readSessionStateFromDatabase(id);
      if (!current || current.filePath === state.filePath) throw error;
      return read(current);
    }
  }

  /** Exact persisted metadata and a fresh bounded tail; no global discovery or full metrics. */
  async getSessionObservation(id: string): Promise<AgentSession | null> {
    const observation = await this.withExactRollout(id, async state => ({ state, tail: await this.readSessionTail(state.filePath) }));
    if (!observation) return null;
    const { state, tail } = observation;
    return {
      id, harness: "codex", title: state.title || "Untitled session",
      cwd: state.cwd || process.cwd(), hostId: localSessionHostId(), model: tail?.model || state.model,
      // Persisted lifecycle is metadata, not a live native turn observation.
      status: "stopped", needsPermission: false,
      lastActivity: new Date(tail?.updatedAtMs || state.updatedAtMs || 0).toISOString(),
      lastMessage: tail?.lastMessage || state.lastMessage,
      meta: {
        sessionIndexPath: join(this.codexDir, "session_index.jsonl"),
        sessionFilePath: state.filePath,
        ...(state.parentThreadId ? { parentThreadId: state.parentThreadId } : {}),
        ...(state.threadSource ? { threadSource: state.threadSource } : {}),
        ...(state.agentRole ? { agentRole: state.agentRole } : {}),
        ...(tail?.automationStop ? { automationStop: tail.automationStop } : {}),
        pinned: state.pinned ?? false,
      },
    };
  }

  async findNativeNamedThreads(name: string, cwd: string): Promise<Array<{ id: string; name: string; cwd: string }> | null> {
    const databasePath = join(this.codexDir, "state_5.sqlite");
    if (!existsSync(databasePath)) return null;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(databasePath, { readOnly: true });
      try {
        db.exec("pragma busy_timeout=5000");
        const columns = new Set((db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>)
          .map((column) => column.name)
          .filter((column): column is string => typeof column === "string"));
        if (!["id", "name", "cwd"].every((column) => columns.has(column))) return null;
        const archiveFilter = columns.has("archived")
          ? " and (archived = 0 or archived is null)"
          : columns.has("archived_at") ? " and archived_at is null" : "";
        const rows = db.prepare(`select id, name, cwd from threads where name = ?${archiveFilter}`)
          .all(name) as Array<{ id?: unknown; name?: unknown; cwd?: unknown }>;
        const canonicalCwd = await realpath(cwd).catch(() => cwd);
        const matches: Array<{ id: string; name: string; cwd: string }> = [];
        for (const row of rows) {
          if (typeof row.id !== "string" || typeof row.name !== "string" || typeof row.cwd !== "string") continue;
          if (row.cwd !== cwd && await realpath(row.cwd).catch(() => row.cwd) !== canonicalCwd) continue;
          matches.push({ id: row.id, name: row.name, cwd: row.cwd });
        }
        return matches;
      } finally {
        db.close();
      }
    } catch {
      return null;
    }
  }

  async setSessionPinned(id: string, pinned: boolean): Promise<ControlResult> {
    const databasePath = join(this.codexDir, "state_5.sqlite");
    if (!existsSync(databasePath)) return { ok: false, error: "Codex state database is unavailable" };
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(databasePath);
      try {
        db.exec("pragma busy_timeout=5000");
        const columns = db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>;
        if (!columns.some((column) => column.name === "is_pinned")) {
          return { ok: false, error: "Codex state database does not expose is_pinned" };
        }
        const changed = db.prepare("update threads set is_pinned = ? where id = ?").run(pinned ? 1 : 0, id);
        if (Number(changed.changes) !== 1) return { ok: false, error: `Codex session ${id} is missing from the state database` };
        const cached = this.sessionStatesCache?.get(id);
        if (cached) cached.pinned = pinned;
        return { ok: true, sessionId: id };
      } finally {
        db.close();
      }
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
  }

  async readQuota(): Promise<unknown> { return this.quotaReader ? this.quotaReader() : readCodexUsage(join(process.env.CODEX_HOME || this.codexDir, "auth.json")); }

  async sendMessage(id: string, options: SendMessageOptions): Promise<ControlResult> {
    try { await assertCodexQuota("cli/exec-resume", () => this.readQuota()); }
    catch (error) { if(error instanceof CodexQuotaBlockedError) return {ok:false,notSubmitted:true,admitted:false,nonRetryable:true,error:error.message}; throw error; }
    const session = await this.getSession(id);
    if (!session) return { ok: false, error: `Session ${id} not found` };

    // `codex <prompt>` starts an unrelated conversation. exec resume attaches
    // the prompt to the indexed thread while remaining suitable for an MCP call.
    const args = ["exec", "resume"];
    if (session.model) args.push("--model", session.model);
    args.push(id, options.message);

    try {
      const stopStore = getHumanStopStore();
      if (await stopStore.observe(session)) {
        return { ok: false, error: `Codex session ${id} is held by a manual stop; prompt was dropped` };
      }
      if (options.origin !== "human") {
        await stopStore.rememberGeneratedPrompt("codex", id, options.message);
      }
      if (await stopStore.isHeld("codex", id)) return { ok: false, error: `Codex session ${id} is held by a manual stop; prompt was dropped` };
    } catch (error) {
      return { ok: false, error: `Codex prompt preflight failed: ${error instanceof Error ? error.message : String(error)}` };
    }
    if (options.queue) {
      spawnDetachedWorkload(this.codexBin, args, { label: "codex-queue", cwd: session.cwd, stdio: "ignore" });
      return { ok: true };
    }

    try {
      await execFileAsync(this.codexBin, args, { cwd: session.cwd, timeout: 300000 });
      return { ok: true };
    } catch (err) {
      return { ok: false, error: (err as Error).message };
    }
  }

  async stopSession(id: string): Promise<{ ok: boolean; error?: string }> {
    const runningPids = await this.getRunningCodexPids();
    const pid = runningPids.get(id);
    if (!pid) return { ok: false, error: `No running process found for session ${id}` };

    try {
      process.kill(pid, "SIGTERM");
      return { ok: true };
    } catch (err) {
      return { ok: false, error: (err as Error).message };
    }
  }

  async respondPermission(
    _sessionId: string,
    _permissionId: string,
    _response: "allow" | "deny",
    _remember?: boolean
  ): Promise<{ ok: boolean; error?: string }> {
    return {
      ok: false,
      error: "Codex CLI does not support remote permission response. Configure permissions when starting the session.",
    };
  }

  async setPermissions(_sessionId: string, options: SetPermissionsOptions): Promise<{ ok: boolean; error?: string }> {
    if (options.allowedTools || options.mode) {
      return {
        ok: false,
        error: "Codex CLI permissions are set at launch time via --ask-for-approval and --sandbox.",
      };
    }
    return { ok: true };
  }

  async changeModel(_sessionId: string, model: string): Promise<{ ok: boolean; error?: string }> {
    const configFile = join(this.codexDir, "config.json");
    try {
      const config = JSON.parse(await readFile(configFile, "utf-8")) as Record<string, unknown>;
      config.model = model;
      await writeFile(configFile, JSON.stringify(config, null, 2));
      return { ok: true, error: `Default model updated to '${model}' in ${configFile}. Applies to new sessions only.` };
    } catch {
      return {
        ok: false,
        error: `Codex cannot change model for existing sessions. Start new sessions with --model ${model}.`,
      };
    }
  }

  async listModels() {
    const { CodexAppServerAdapter } = await import("./codex-app-server.js");
    const native = new CodexAppServerAdapter({ codexBin: this.codexBin, codexDir: this.codexDir, requestTimeoutMs: 2400,
      signal: AbortSignal.timeout(2450) });
    try { return await native.listModels(); }
    finally { await native.dispose(); }
  }

  async getSessionMessages(id: string, limit = 12): Promise<SessionMessageView[] | null> {
    const messages = await this.withCurrentSessionState(id, async (state) => {
      const file = await open(state.filePath, "r");
      try {
        const fileStat = await file.stat();
        const target = Math.max(1, Math.min(limit, 50));
        let bytesToRead = Math.min(fileStat.size, 256 * 1024);
        let bestMessages: SessionMessageView[] = [];
        while (bytesToRead <= Math.min(fileStat.size, 4 * 1024 * 1024)) {
          const buffer = Buffer.alloc(bytesToRead);
          const { bytesRead } = await file.read(buffer, 0, bytesToRead, fileStat.size - bytesToRead);
          const startByte = bytesToRead === fileStat.size ? 0 : Math.max(0, buffer.subarray(0, bytesRead).indexOf(10) + 1);
          const lines = buffer.subarray(startByte, bytesRead).toString("utf8").split("\n");
          const currentMessagesById = new Map<string, SessionMessageView>();
          let contextTurnId: string | undefined;
          let recordOffset = fileStat.size - bytesToRead + startByte;
          for (let index = 0; index < lines.length; index++) {
            try {
              const item = JSON.parse(lines[index]) as CodexTranscriptItem & { timestamp?: string };
              if (item.type === "turn_context" || item.type === "event_msg" && item.payload?.type === "task_started") {
                contextTurnId = item.payload?.turn_id || undefined;
              }
              const message = mapCodexMessage(id, item, recordOffset, contextTurnId);
              if (message) appendCodexMessage(currentMessagesById, message);
              if (item.type === "event_msg" && ["task_complete", "turn_aborted"].includes(item.payload?.type || "")) contextTurnId = undefined;
            } catch { /* partial or non-message line */ }
            recordOffset += Buffer.byteLength(lines[index], "utf8") + 1;
          }
          const currentMessages = [...currentMessagesById.values()];
          bestMessages = currentMessages;
          if (currentMessages.length >= target || bytesToRead === fileStat.size) return tailCodexMessages(currentMessages, target);
          const next = Math.min(fileStat.size, bytesToRead * 2);
          if (next === bytesToRead) return tailCodexMessages(currentMessages, target);
          bytesToRead = next;
        }
        return tailCodexMessages(bestMessages, target);
      } finally {
        await file.close();
      }
    });
    return messages ?? null;
  }

  async getFirstUserMessage(id: string): Promise<SessionMessageView | null> {
    const message = await this.withCurrentSessionState(id, async (state) => {
      const stream = createReadStream(state.filePath, { encoding: "utf8" });
      let pending = "";
      let recordOffset = 0;
      const firstUser = (line: string): SessionMessageView | null => {
        try {
          const item = JSON.parse(line) as CodexTranscriptItem & { timestamp?: string };
          const message = mapCodexMessage(id, item, recordOffset);
          return message?.role === "user" ? message : null;
        } catch { return null; }
      };
      try {
        for await (const chunk of stream) {
          pending += chunk;
          let newline: number;
          while ((newline = pending.indexOf("\n")) >= 0) {
            const line = pending.slice(0, newline);
            const message = firstUser(line);
            if (message) return message;
            recordOffset += Buffer.byteLength(line, "utf8") + 1;
            pending = pending.slice(newline + 1);
          }
        }
        return pending ? firstUser(pending) : null;
      } finally {
        stream.destroy();
      }
    });
    return message ?? null;
  }

  async getTranscript(id: string): Promise<string | null> {
    try {
      const content = await this.withCurrentSessionState(id, (state) => readFile(state.filePath, "utf-8"));
      if (content === undefined) return null;
      const messages = content.split("\n").flatMap((line) => this.extractTranscriptMessage(line));
      return messages.join("\n\n") || null;
    } catch {
      return null;
    }
  }

  async getCodexHistoryPage(id: string, limit: number, cursor?: string) {
    return this.withExactRollout(id, async state => {
      const runner = fileURLToPath(new URL("../../dist/codex-history/codex-rollout-page.mjs", import.meta.url));
      const args = ["--disable-warning=ExperimentalWarning", runner, state.filePath, id, String(limit)];
      if (cursor !== undefined) args.push(cursor);
      const { stdout } = await execFileAsync(process.execPath, args, {
        timeout: 20_000, maxBuffer: MAX_NATIVE_TRANSCRIPT_SNAPSHOT_BYTES,
      }).catch(async () => {
        // Preserve ENOENT for the exact-index retry when the file moved.
        await stat(state.filePath);
        throw new Error("Не удалось прочитать страницу файла Codex. Обновите историю сессии.");
      });
      const page = JSON.parse(stdout) as { rows: { offset: number; line: string }[]; nextCursor: string | null };
      return { events: projectCodexRolloutPage(page.rows, id), nextCursor: page.nextCursor };
    });
  }

  async getRawTranscript(id: string, signal?: AbortSignal): Promise<RawTranscriptExport | null> {
    try {
      const result = await this.withCurrentSessionState<RawTranscriptExport>(id, async (state) => {
        const [root, file] = await Promise.all([realpath(this.codexDir), realpath(state.filePath)]);
        const path = relative(root, file);
        if (!path || path === ".." || path.startsWith("../") || isAbsolute(path)) throw new Error("codex_transcript_outside_storage");
        return { bytes: await readFile(file, { signal }), complete: true,
          source: { kind: "native-file", location: file, format: "jsonl" }, timestampCoverage: "native" };
      });
      return result ?? null;
    } catch {
      return null;
    }
  }

  private async readSessionMetrics(filePath: string): Promise<{
    model?: string;
    messageCount: number;
    durationSec?: number;
    totalTokens?: number;
    inputTokens?: number;
    outputTokens?: number;
    cachedInputTokens?: number;
  }> {
    try {
      // Metrics need one record at a time, not a second in-memory copy of a
      // potentially hundreds-of-MiB native rollout and its split line array.
      const stream = createReadStream(filePath, { encoding: "utf8" });
      const lines = createInterface({ input: stream, crlfDelay: Infinity });
      let readError: unknown;
      stream.on("error", (error) => { readError = error; lines.close(); });
      let model: string | undefined;
      let messageCount = 0;
      let firstTimestampMs: number | undefined;
      let lastTimestampMs: number | undefined;
      let totalTokens: number | undefined;
      let inputTokens: number | undefined;
      let outputTokens: number | undefined;
      let cachedInputTokens: number | undefined;
      try {
        for await (const line of lines) {
          if (!line.trim()) continue;
          try {
            const item = JSON.parse(line) as {
              timestamp?: string;
              type?: string;
              payload?: {
                type?: string;
                role?: string;
                model?: string;
                info?: { total_token_usage?: Record<string, unknown> };
              };
            };
            const timestampMs = Date.parse(item.timestamp || "");
            if (Number.isFinite(timestampMs)) {
              firstTimestampMs = firstTimestampMs === undefined ? timestampMs : Math.min(firstTimestampMs, timestampMs);
              lastTimestampMs = lastTimestampMs === undefined ? timestampMs : Math.max(lastTimestampMs, timestampMs);
            }
            if (item.type === "turn_context" && typeof item.payload?.model === "string") model = item.payload.model;
            if (item.type === "response_item" && item.payload?.type === "message" && (item.payload.role === "user" || item.payload.role === "assistant")) messageCount += 1;
            if (item.type === "event_msg" && item.payload?.type === "token_count") {
              const usage = item.payload.info?.total_token_usage;
              const number = (key: string) => typeof usage?.[key] === "number" ? usage[key] as number : undefined;
              totalTokens = number("total_tokens") ?? totalTokens;
              inputTokens = number("input_tokens") ?? inputTokens;
              outputTokens = number("output_tokens") ?? outputTokens;
              cachedInputTokens = number("cached_input_tokens") ?? cachedInputTokens;
            }
          } catch { /* ignore a partial line while Codex is writing */ }
        }
        if (readError) throw readError;
      } finally {
        lines.close();
        stream.destroy();
      }
      return {
        model,
        messageCount,
        durationSec: firstTimestampMs !== undefined && lastTimestampMs !== undefined ? Math.max(0, Math.round((lastTimestampMs - firstTimestampMs) / 1000)) : undefined,
        totalTokens, inputTokens, outputTokens, cachedInputTokens,
      };
    } catch {
      return { messageCount: 0 };
    }
  }

  private extractTranscriptMessage(line: string): string[] {
    try {
      const item = JSON.parse(line) as CodexTranscriptItem;
      if (item.type !== "response_item" || item.payload?.type !== "message") return [];
      const text = item.payload.content
        ?.filter((part) => part.type === "input_text" || part.type === "output_text")
        .map((part) => part.text || "")
        .join("\n")
        .trim();
      return text ? [`${item.payload.role || "unknown"}: ${text.slice(0, 2000)}`] : [];
    } catch {
      return [];
    }
  }

  private async readSessionIndex(): Promise<{ entries: CodexSessionIndexEntry[]; exhaustive: boolean }> {
    try {
      const content = await readFile(join(this.codexDir, "session_index.jsonl"), "utf-8");
      const byId = new Map<string, CodexSessionIndexEntry>();
      let exhaustive = true;
      for (const line of content.split("\n")) {
        if (!line.trim()) continue;
        try {
          const entry = JSON.parse(line) as CodexSessionIndexEntry;
          if (typeof entry.id !== "string") {
            exhaustive = false;
            continue;
          }
          const previous = byId.get(entry.id);
          if (!previous || String(entry.updated_at || "") >= String(previous.updated_at || "")) byId.set(entry.id, entry);
        } catch {
          exhaustive = false;
        }
      }
      return { entries: [...byId.values()], exhaustive };
    } catch {
      return { entries: [], exhaustive: false };
    }
  }

  private async readSessionStates(): Promise<Map<string, CodexSessionState>> {
    const indexed = await this.readSessionStatesFromDatabase();
    if (indexed) return indexed;
    const result = new Map<string, CodexSessionState>();
    const sessionFiles = await this.findJsonlFiles(join(this.codexDir, "sessions"));
    await Promise.all(sessionFiles.map(async (filePath) => {
      try {
        const header = await this.readSessionHeader(filePath);
        const sessionId = this.getHeaderSessionId(header);
        if (sessionId) {
          const tail = await this.readSessionTail(filePath);
          const state: CodexSessionState = {
            cwd: this.getHeaderString(header, "cwd"),
            filePath,
            lastMessage: tail.lastMessage,
            // The initial turn context persists the model for the thread. A
            // tail context wins when a later turn explicitly changed it.
            model: tail.model || this.extractLatestTurnModel(header),
            status: tail.status,
            automationStop: tail.automationStop,
            ...this.extractLineage(header),
            updatedAtMs: tail.updatedAtMs,
          };
          const current = result.get(sessionId);
          const merged = {
            ...state,
            parentThreadId: (state.parentThreadId && state.parentThreadId !== sessionId)
              ? state.parentThreadId
              : current?.parentThreadId !== sessionId ? current?.parentThreadId : undefined,
            threadSource: state.threadSource || current?.threadSource,
            agentRole: state.agentRole || current?.agentRole,
          };
          if (!current || state.updatedAtMs >= current.updatedAtMs) result.set(sessionId, merged);
          else if (merged.parentThreadId && !current.parentThreadId) result.set(sessionId, { ...current, ...merged, updatedAtMs: current.updatedAtMs });
        }
      } catch {
        // Ignore incomplete or corrupt rollout files while Codex is writing them.
      }
    }));
    return result;
  }

  /**
   * Modern Codex already indexes rollout paths and metadata in state_5.sqlite.
   * Reading that index avoids reparsing hundreds of megabytes across thousands
   * of archived JSONL files on every control-plane refresh.
   */
  private async readSessionStatesFromDatabase(): Promise<Map<string, CodexSessionState> | null> {
    const databasePath = join(this.codexDir, "state_5.sqlite");
    if (!existsSync(databasePath)) return null;
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(databasePath, { readOnly: true });
      try {
        db.exec("pragma busy_timeout=5000");
        const edges = new Map((db.prepare("select child_thread_id, parent_thread_id from thread_spawn_edges").all() as Array<{
          child_thread_id: string; parent_thread_id: string;
        }>).map((row) => [row.child_thread_id, row.parent_thread_id]));
        const columns = db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>;
        const pinnedColumn = columns.some((column) => column.name === "is_pinned") ? "is_pinned" : "0 as is_pinned";
        const rows = db.prepare(`
          select id, rollout_path, cwd, model, preview, updated_at_ms, thread_source, agent_role, ${pinnedColumn}
          from threads
        `).all() as Array<{
          id: string; rollout_path: string; cwd?: string; model?: string; preview?: string;
          updated_at_ms?: number; thread_source?: string; agent_role?: string; is_pinned?: number;
        }>;
        const result = new Map<string, CodexSessionState>();
        for (const row of rows) {
          if (!row.id || !row.rollout_path) continue;
          result.set(row.id, {
            cwd: row.cwd,
            filePath: row.rollout_path,
            lastMessage: row.preview,
            model: row.model,
            parentThreadId: edges.get(row.id),
            threadSource: row.thread_source,
            agentRole: row.agent_role,
            pinned: row.is_pinned === 1,
            updatedAtMs: normalizeEpochMs(row.updated_at_ms),
          });
        }
        // Probe only the newest native rollouts for lifecycle markers. Twenty
        // covers the visible concurrent Desktop set while keeping startup
        // bounded; older rows remain cheap directory entries from SQLite.
        const liveCandidates = [...result.entries()]
          .filter(([, state]) => state.updatedAtMs > 0 && Date.now() - state.updatedAtMs <= 48 * 60 * 60 * 1_000 && existsSync(state.filePath))
          .sort((left, right) => right[1].updatedAtMs - left[1].updatedAtMs)
          .slice(0, 20);
        for (const [id, state] of liveCandidates) {
          await new Promise<void>((resolve) => setImmediate(resolve));
          const tail = await this.readSessionTail(state.filePath);
          state.lastMessage = tail.lastMessage || state.lastMessage;
          state.model = tail.model || state.model;
          state.status = tail.status;
          state.automationStop = tail.automationStop;
          state.updatedAtMs = tail.updatedAtMs;
        }
        return result;
      } finally {
        db.close();
      }
    } catch {
      return null;
    }
  }

  /** Refresh one exact native ID after an archive moved its rollout behind our TTL cache. */
  private async readSessionStateFromDatabase(id: string): Promise<CodexSessionState | null> {
    const databasePath = join(this.codexDir, "state_5.sqlite");
    if (!existsSync(databasePath)) return null;
    const { DatabaseSync } = await import("node:sqlite");
    const db = new DatabaseSync(databasePath, { readOnly: true });
    try {
      db.exec("pragma busy_timeout=5000");
      const columns = new Set((db.prepare("pragma table_info(threads)").all() as Array<{ name?: string }>)
        .map((column) => column.name)
        .filter((name): name is string => typeof name === "string"));
      if (!columns.has("id") || !columns.has("rollout_path")) return null;
      const optional = (column: string, alias = column) => columns.has(column) ? column : `null as ${alias}`;
      const row = db.prepare(`select id, rollout_path, ${optional("name")}, ${optional("cwd")}, ${optional("model")}, ${optional("preview")}, ${optional("updated_at_ms")}, ${optional("thread_source")}, ${optional("agent_role")}, ${optional("is_pinned", "is_pinned")} from threads where id = ? limit 1`)
        .get(id) as {
          id?: unknown; rollout_path?: unknown; name?: unknown; cwd?: unknown; model?: unknown; preview?: unknown;
          updated_at_ms?: unknown; thread_source?: unknown; agent_role?: unknown; is_pinned?: unknown;
        } | undefined;
      if (!row || row.id !== id || typeof row.rollout_path !== "string" || !row.rollout_path) return null;
      let parentThreadId: string | undefined;
      if (existsSync(databasePath)) {
        const edgeColumns = new Set((db.prepare("pragma table_info(thread_spawn_edges)").all() as Array<{ name?: string }>)
          .map((column) => column.name)
          .filter((name): name is string => typeof name === "string"));
        if (edgeColumns.has("child_thread_id") && edgeColumns.has("parent_thread_id")) {
          const edge = db.prepare("select parent_thread_id from thread_spawn_edges where child_thread_id = ? limit 1")
            .get(id) as { parent_thread_id?: unknown } | undefined;
          if (typeof edge?.parent_thread_id === "string" && edge.parent_thread_id !== id) parentThreadId = edge.parent_thread_id;
        }
      }
      return {
        filePath: row.rollout_path,
        ...(typeof row.name === "string" ? { title: row.name } : {}),
        ...(typeof row.cwd === "string" ? { cwd: row.cwd } : {}),
        ...(typeof row.model === "string" ? { model: row.model } : {}),
        ...(typeof row.preview === "string" ? { lastMessage: row.preview } : {}),
        ...(typeof row.thread_source === "string" ? { threadSource: row.thread_source } : {}),
        ...(typeof row.agent_role === "string" ? { agentRole: row.agent_role } : {}),
        ...(parentThreadId ? { parentThreadId } : {}),
        pinned: row.is_pinned === 1,
        updatedAtMs: normalizeEpochMs(typeof row.updated_at_ms === "number" ? row.updated_at_ms : undefined),
      };
    } finally {
      db.close();
    }
  }

  /** Retry one exact-ID operation once if its cached native rollout was moved. */
  private async withCurrentSessionState<T>(
    id: string,
    operation: (state: CodexSessionState) => Promise<T>,
  ): Promise<T | undefined> {
    const states = await this.getSessionStates();
    let state = states.get(id);
    // A newly created native thread may appear after the shared inventory was
    // cached. Refresh this exact ID, without waiting for the inventory TTL.
    if (!state) {
      if (existsSync(join(this.codexDir, "state_5.sqlite"))) {
        state = (await this.readSessionStateFromDatabase(id)) ?? undefined;
      } else {
        state = (await this.readSessionStates()).get(id);
      }
      if (state) states.set(id, state);
    }
    if (!state) return undefined;
    try {
      return await operation(state);
    } catch (error) {
      if (!isFileNotFound(error)) throw error;
      const current = await this.readSessionStateFromDatabase(id);
      if (!current || current.filePath === state.filePath) throw error;
      states.set(id, current);
      return operation(current);
    }
  }

  /** Share one expensive rollout scan across the dashboard, observer and recovery loop. */
  private getSessionStates(): Promise<Map<string, CodexSessionState>> {
    const ttlMs = Math.max(1_000, Number(process.env.AGENT_HERDER_CODEX_STATE_CACHE_MS || 60_000));
    if (this.sessionStatesCache && Date.now() - this.sessionStatesCachedAt < ttlMs) {
      return Promise.resolve(this.sessionStatesCache);
    }
    if (this.sessionStatesRefresh) return this.sessionStatesRefresh;
    this.sessionStatesRefresh = this.readSessionStates()
      .then((states) => {
        this.sessionStatesCache = states;
        this.sessionStatesCachedAt = Date.now();
        return states;
      })
      .finally(() => { this.sessionStatesRefresh = undefined; });
    return this.sessionStatesRefresh;
  }

  private async readSessionHeader(filePath: string): Promise<string> {
    const file = await open(filePath, "r");
    try {
      // Initial turn_context follows large persisted prompts, but remains near
      // the start of the rollout; it supplies the session's persisted model.
      const buffer = Buffer.alloc(128 * 1024);
      const { bytesRead } = await file.read(buffer, 0, buffer.length, 0);
      return buffer.subarray(0, bytesRead).toString("utf-8");
    } finally {
      await file.close();
    }
  }

  private async readSessionTail(filePath: string): Promise<CodexRolloutTail> {
    const file = await open(filePath, "r");
    try {
      const fileStat = await stat(filePath);
      const fileSize = fileStat.size;
      let bytesToRead = Math.min(fileSize, 32 * 1024);
      let buffer = Buffer.alloc(bytesToRead);
      let read = await file.read(buffer, 0, bytesToRead, fileSize - bytesToRead);
      let lines = buffer.subarray(0, read.bytesRead).toString("utf-8").split("\n").reverse();
      let lastMessage: string | undefined;
      let model: string | undefined;
      let status: "running" | "idle" | undefined;
      let nativeSignals = nativeAutomationMetadataFromLines(lines);
      for (const line of lines) {
        if (!lastMessage) {
          const message = this.extractTranscriptMessage(line)[0];
          if (message) lastMessage = message.slice(0, 300);
        }
        if (!model) model = this.extractTurnModel(line);
        if (!status) status = this.extractLifecycleStatus(line);
        if (lastMessage && model && status && nativeSignals.automationStop) break;
      }
      if (!status
        && Date.now() - fileStat.mtimeMs <= 48 * 60 * 60 * 1_000
        && bytesToRead < Math.min(fileSize, 4 * 1024 * 1024)) {
        bytesToRead = Math.min(fileSize, 4 * 1024 * 1024);
        buffer = Buffer.alloc(bytesToRead);
        read = await file.read(buffer, 0, bytesToRead, fileSize - bytesToRead);
        lines = buffer.subarray(0, read.bytesRead).toString("utf-8").split("\n").reverse();
        nativeSignals = nativeAutomationMetadataFromLines(lines);
        for (const line of lines) {
          status = this.extractLifecycleStatus(line);
          if (status) break;
        }
      }
      const activeWindowMs = Number(process.env.AGENT_HERDER_ACTIVE_WINDOW_MS || 5 * 60 * 1_000);
      if (status === "running" && Date.now() - fileStat.mtimeMs > activeWindowMs) status = "idle";
      return { lastMessage, model, status, ...nativeSignals, updatedAtMs: fileStat.mtimeMs };
    } finally {
      await file.close();
    }
  }

  private extractLifecycleStatus(line: string): "running" | "idle" | undefined {
    try {
      const item = JSON.parse(line) as { type?: string; payload?: { type?: string } };
      if (item.type !== "event_msg") return undefined;
      if (item.payload?.type === "task_started") return "running";
      if (item.payload?.type === "task_complete" || item.payload?.type === "turn_aborted") return "idle";
      return undefined;
    } catch {
      return undefined;
    }
  }

  private extractTurnModel(line: string): string | undefined {
    try {
      const item = JSON.parse(line) as CodexTranscriptItem;
      return item.type === "turn_context" && typeof item.payload?.model === "string"
        ? item.payload.model
        : undefined;
    } catch {
      return undefined;
    }
  }

  private extractLatestTurnModel(content: string): string | undefined {
    for (const line of content.split("\n").reverse()) {
      const model = this.extractTurnModel(line);
      if (model) return model;
    }
    return undefined;
  }

  private getHeaderString(header: string, key: "session_id" | "cwd"): string | undefined {
    const match = header.match(new RegExp(`"${key}":"((?:[^"\\\\]|\\\\.)*)"`));
    if (!match) return undefined;
    try {
      return JSON.parse(`"${match[1]}"`) as string;
    } catch {
      return undefined;
    }
  }

  private getHeaderSessionId(header: string): string | undefined {
    const firstLine = header.split("\n").find(line => /"type"\s*:\s*"session_meta"/u.test(line));
    if (firstLine) {
      try {
        const row = JSON.parse(firstLine) as { type?: string; payload?: Record<string, unknown> };
        const payload = row?.type === "session_meta" ? row.payload : undefined;
        if (typeof payload?.id === "string") return payload.id;
        if (typeof payload?.session_id === "string") return payload.session_id;
      } catch {
        // Fall through to the legacy header parser.
      }
    }
    return this.getHeaderString(header, "session_id");
  }

  private extractLineage(header: string): Pick<CodexSessionState, "parentThreadId" | "threadSource" | "agentRole"> {
    const firstLine = header.split("\n").find((line) => line.includes('"type":"session_meta"'));
    if (!firstLine) return {};
    try {
      const payload = (JSON.parse(firstLine) as { payload?: Record<string, unknown> }).payload;
      if (!payload) return {};
      const source = typeof payload.source === "object" && payload.source
        ? (payload.source as Record<string, unknown>)
        : undefined;
      const subagent = source?.subagent && typeof source.subagent === "object"
        ? source.subagent as Record<string, unknown>
        : undefined;
      const spawn = subagent?.thread_spawn && typeof subagent.thread_spawn === "object"
        ? subagent.thread_spawn as Record<string, unknown>
        : undefined;
      const parentThreadId = typeof payload.parent_thread_id === "string"
        ? payload.parent_thread_id
        : typeof spawn?.parent_thread_id === "string" ? spawn.parent_thread_id : undefined;
      const threadSource = typeof payload.thread_source === "string" ? payload.thread_source : undefined;
      const agentRole = typeof payload.agent_role === "string" ? payload.agent_role
        : typeof payload.agent_nickname === "string" ? payload.agent_nickname : undefined;
      return { parentThreadId, threadSource, agentRole };
    } catch {
      return {};
    }
  }

  private async findJsonlFiles(directory: string): Promise<string[]> {
    try {
      const entries = await readdir(directory, { withFileTypes: true });
      const nested = await Promise.all(entries.map(async (entry) => {
        const path = join(directory, entry.name);
        if (entry.isDirectory()) return this.findJsonlFiles(path);
        return entry.isFile() && entry.name.endsWith(".jsonl") ? [path] : [];
      }));
      return nested.flat();
    } catch {
      return [];
    }
  }

  private async getRunningCodexPids(): Promise<Map<string, number>> {
    const result = new Map<string, number>();
    try {
      const { stdout } = await execFileAsync("pgrep", ["-af", "codex"], { timeout: 5000 });
      for (const line of stdout.split("\n")) {
        const match = line.match(/^(\d+)\s+.*\bcodex\b.*\bexec\s+resume\s+(\S+)/);
        if (match) result.set(match[2], parseInt(match[1], 10));
      }
    } catch {
      // pgrep returns non-zero when no Codex processes are running.
    }
    return result;
  }

  private reconcilePersistedStatus(
    state: CodexSessionState | undefined,
    openRolloutPaths: Set<string> | null,
  ): CodexSessionState["status"] {
    if (state?.status !== "running" || openRolloutPaths === null || !state.filePath) return state?.status;
    const filePath = existsSync(state.filePath) ? realpathSync(state.filePath) : state.filePath;
    return openRolloutPaths.has(filePath) ? "running" : "idle";
  }

  /**
   * A live Codex writer keeps its rollout open. Lifecycle JSONL can end at
   * task_started when that process dies, so file age alone leaves a dead turn
   * looking active until the stale window expires. Linux /proc gives an
   * immediate, read-only liveness signal; other platforms retain the bounded
   * timestamp fallback.
   */
  private async getOpenCodexRolloutPaths(): Promise<Set<string> | null> {
    if (!existsSync("/proc")) return null;
    const result = new Set<string>();
    const pids = await this.getCodexCandidatePids();
    if (pids === null) return null;
    const inspections = await Promise.all(pids.map((pid) => this.inspectCodexProcessRollouts(pid)));
    if (inspections.some((inspection) => inspection === null)) return null;
    for (const inspection of inspections) {
      for (const rolloutPath of inspection || []) result.add(rolloutPath);
    }
    return result;
  }

  private async inspectCodexProcessRollouts(pid: string): Promise<Set<string> | null> {
    let commandLine: string;
    let descriptors: string[];
    try {
      commandLine = await readFile(`/proc/${pid}/cmdline`, "utf8");
      const argv0 = commandLine.split("\0", 1)[0] || "";
      if (!/^codex(?:-|$)/.test(basename(argv0))) return new Set();
      descriptors = await readdir(`/proc/${pid}/fd`);
    } catch {
      // A short-lived or unreadable process has not provided evidence that it
      // owns one of our rollout files, so it cannot make the whole scan unknown.
      return new Set();
    }

    const result = new Set<string>();
    const sessionRoot = join(this.codexDir, "sessions");
    const canonicalSessionRoot = existsSync(sessionRoot) ? realpathSync(sessionRoot) : sessionRoot;
    let relevantComplete = true;
    await Promise.all(descriptors.map(async (descriptor) => {
      let target: string;
      try {
        target = await readlink(`/proc/${pid}/fd/${descriptor}`);
      } catch {
        // Volatile sockets and unrelated descriptors routinely disappear.
        return;
      }
      if (!target.startsWith(`${canonicalSessionRoot}/`) || !target.endsWith(".jsonl")) return;
      try {
        const fdInfo = await readFile(`/proc/${pid}/fdinfo/${descriptor}`, "utf8");
        const flags = fdInfo.match(/^flags:\s*([0-7]+)$/m)?.[1];
        if (!flags) {
          relevantComplete = false;
          return;
        }
        const accessMode = Number.parseInt(flags, 8) & 0b11;
        if (accessMode === 1 || accessMode === 2) result.add(target);
      } catch {
        // We already proved this descriptor targets our rollout; losing its
        // access-mode evidence must fail closed to avoid a duplicate writer.
        relevantComplete = false;
      }
    }));
    return relevantComplete ? result : null;
  }

  private async getCodexCandidatePids(): Promise<string[] | null> {
    let processList = "";
    try {
      ({ stdout: processList } = await execFileAsync("pgrep", ["-af", "codex"], { timeout: 5000 }));
    } catch (error) {
      const code = (error as { code?: unknown }).code;
      if (code === 1 || code === "1") return [];
      return null;
    }
    return processList.split("\n")
      .map((line) => line.match(/^(\d+)\s/)?.[1])
      .filter((pid): pid is string => !!pid);
  }
}

function normalizeEpochMs(value: number | undefined): number {
  if (!Number.isFinite(value) || !value || value < 0) return 0;
  let normalized = value;
  while (normalized > 10_000_000_000_000) normalized /= 1_000;
  if (normalized < 10_000_000_000) normalized *= 1_000;
  return normalized;
}

function isFileNotFound(error: unknown): boolean {
  return Boolean(error && typeof error === "object" && "code" in error && error.code === "ENOENT");
}
