import { createCatalogCache } from "../model-catalog/cache.js";
import { taskOptions } from "../effort-tier-policy.js";
import { recordProjectLifecycle } from "../project-integration.js";
import { projectReleaseLeases } from "../project-release-lease.js";
import {meshDiscoveryTimeoutMs} from "../mesh/discovery-timeout.js";
import type { ResumeAfterBackend } from "../resume-after.js";
import { HarnessAdapter, AgentSession, type SendMessageResult } from "../types/index.js";
import { isShortSessionId, sessionShortId } from "../session-short-id.js";
import { z } from "zod";
import { getHumanStopStore } from "../human-stop-store.js";
import { resolveAutopilotStateDir } from "../autopilot/state-dir.js";
import { forceUnlock } from "../autopilot-hook.js";
import { readExactCodexActiveSession } from "../adapters/codex-active-runtime.js";
import { MeshDeliveryLedger } from "../mesh/delivery-ledger.js";
import {
  ListAgentsSchema,
  AgentInfoSchema,
  FindParentSchema,
  ListChildrenSchema,
  ExportTranscriptSchema,
  SendMessageSchema,
  CreateSessionSchema,
  NewOrResumeSchema,
  DeliverSchema,
  StopAgentSchema,
  RespondPermissionSchema,
  SetPermissionsSchema,
  ResumeAgentSchema,
  ChangeModelSchema,
  ListModelsSchema,
  AuditWorktreesSchema,
  SaveMessageToFileSchema,
} from "./definitions.js";
import { throwIfAborted } from "../abort-utils.js";
import { automaticDeliveryHeld, holdManualStop, HUMAN_STOP_MESSAGE } from "../human-stop-actions.js";
import { buildMessageProvenanceHeader } from "../message-provenance.js";
import { compactAutomaticMessage, readLongMessage, saveLongMessageToWorkspace } from "../long-messages.js";
import { createNamedSession, newOrResumeNamedSession, deliverNamedSession, selectDeliveryModel, registeredChildren, rememberSessionParent, type ExternalDeliveryRecorder } from "../named-session.js";
import { automationDisarmDecisionWithWork, sessionWorkKey, AutomationDisarmStore } from "../automation-disarm/index.js";
import { homedir, hostname } from "node:os";
import { createHash } from "node:crypto";
import { join, relative, resolve, sep } from "node:path";
import { realpath } from "node:fs/promises";
import { auditWorktrees } from "../worktree-audit.js";
import { BrowserWakeService } from "../browser-wake.js";
import { deliveryBudgetFor } from "../coordination-delivery-budget.js";
import type { UserMessageDelivery, UserMessageRoute } from "../user-message-delivery.js";
import type { TrustedMeshIngress } from "../mesh/authenticated-ingress.js";
import { coordinationNotes, normalizeHostId } from "../coordination-notes.js";
import { withSessionLabelMeta } from "../session-labels.js";
import { unwrapResult, type NativeReceipt } from "../mesh/protocol.js";
import type { GptAdminTransport } from "../mesh/gptadmin.js";
import { fleetDirectTransport } from "../mesh/fleet-direct-transport.js";
import { isCoordinationActive, sendCurrentTurnOnly, skippedCoordination, previousCoordinationReceipt } from "../coordination-active-delivery.js";
import { deferredMessages, isBusyCodexWriter, parkForDelivery, withDeferred } from "../deferred-messages.js";
import { respondToNativePermission } from "../permission-control/reply.js";
import {
  buildTranscriptArchiveCard,
  transcriptArchiveFromEnvironment,
  type ArchivedTranscript,
  type TranscriptArchive,
  type TranscriptArchiveResult,
} from "../transcript-archive.js";

/**
 * Format an agent session for display as MCP tool result text.
 */
export function formatSession(s: AgentSession, verbose = false): string {
  const lines = [
    `[${s.harness}] ${s.id}`,
    `  Status: ${s.status}${s.needsPermission ? " ⚠ NEEDS INPUT" : ""}`,
    `  Title: ${s.title}`,
    `  Model: ${s.model || "unknown"}`,
    `  CWD: ${s.cwd}`,
    `  Last active: ${s.lastActivity}`,
  ];
  if (s.costUsd !== undefined) lines.push(`  Cost: $${s.costUsd.toFixed(4)}`);
  if (s.durationSec !== undefined) lines.push(`  Duration: ${Math.round(s.durationSec)}s`);
  if (s.messageCount !== undefined) lines.push(`  Messages: ${s.messageCount}`);
  if (s.lastMessage) {
    lines.push(`  Last message: ${s.lastMessage}`);
  }
  if (s.needsPermission && s.permissionDetails) {
    lines.push(`  Permission request: [${s.permissionDetails.id}] ${s.permissionDetails.type}: ${s.permissionDetails.description}`);
    if (s.permissionDetails.toolName) lines.push(`    Tool: ${s.permissionDetails.toolName}`);
  }
  if (verbose && s.meta && Object.keys(s.meta).length > 0) {
    lines.push(`  Meta: ${JSON.stringify(s.meta)}`);
  }
  return lines.join("\n");
}

type TranscriptSelection = {
  mode: "latest" | "search";
  query?: string;
  latestMessages: number;
  contextMessages: number;
  maxChars: number;
};

function selectTranscript(transcript: string, options: TranscriptSelection): string {
  const blocks = transcript.split(/\n{2,}/).map((block) => block.trim()).filter(Boolean);
  if (blocks.length === 0) return "(transcript is empty)";
  if (options.mode === "search" && !options.query?.trim()) return "Transcript search requires a query.";

  const selected = new Set<number>();
  const addLatest = (): void => {
    const start = Math.max(0, blocks.length - options.latestMessages);
    for (let index = start; index < blocks.length; index += 1) selected.add(index);
  };

  if (options.mode === "latest") addLatest();

  if (options.mode === "search") {
    const terms = options.query!.toLowerCase().split(/\s+/).filter(Boolean);
    const ranked = blocks
      .map((block, index) => {
        const lower = block.toLowerCase();
        const score = terms.reduce((total, term) => total + (lower.split(term).length - 1), 0);
        return { index, score };
      })
      .filter((entry) => entry.score > 0)
      .sort((left, right) => right.score - left.score || right.index - left.index)
      .slice(0, options.latestMessages);

    for (const match of ranked) {
      const start = Math.max(0, match.index - options.contextMessages);
      const end = Math.min(blocks.length - 1, match.index + options.contextMessages);
      for (let index = start; index <= end; index += 1) selected.add(index);
    }
    if (ranked.length === 0) return `(no transcript messages matched query: ${options.query})`;
  }

  const result = [...selected].sort((left, right) => left - right).map((index) => blocks[index]).join("\n\n");
  if (result.length <= options.maxChars) return result;
  const clipped = options.mode === "latest" ? result.slice(-options.maxChars) : result.slice(0, options.maxChars);
  return `[truncated to ${options.maxChars} characters]\n${clipped}`;
}

/**
 * Expand a path that may contain ~ or environment variables.
 */
function expandPath(p: string): string {
  return resolve(p.replace(/^~/, homedir()));
}

/**
 * Find an adapter and session by session ID.
 */
export async function findSession(
  adapters: Map<string, HarnessAdapter>,
  sessionId: string,
  harness?: string
): Promise<{ adapter: HarnessAdapter; session: AgentSession } | null> {
  const searchAdapters = harness
    ? [adapters.get(harness)].filter(Boolean) as HarnessAdapter[]
    : [...adapters.values()];

  const exactMatches: Array<{ adapter: HarnessAdapter; session: AgentSession }> = [];
  for (const adapter of searchAdapters) {
    try {
      const session = await adapter.getSession(sessionId);
      if (session) exactMatches.push({ adapter, session });
    } catch {
      continue;
    }
  }
  if (exactMatches.length === 1) return exactMatches[0]!;
  if (exactMatches.length > 1) throw new Error(`session_ambiguous:${JSON.stringify(exactMatches.map(({session}) => ({id:session.id,harness:session.harness,hostId:session.hostId ?? hostname(),title:session.title,cwd:session.cwd,lastActivity:session.lastActivity})))}`);
  // A short id (z3f9a) names one session indirectly: resolve it through the
  // same bounded listing the callers already see. Exact native ids keep the
  // direct path above, so this fallback only runs when nothing matched.
  if (isShortSessionId(sessionId)) {
    const matches: Array<{ adapter: HarnessAdapter; session: AgentSession }> = [];
    for (const adapter of searchAdapters) {
      try {
        for (const row of await adapter.listSessions({ limit: 200 })) {
          if (sessionShortId(row.harness, row.id) === sessionId) matches.push({ adapter, session: row });
        }
      } catch {
        continue;
      }
    }
    if (matches.length === 1) return matches[0]!;
    if (matches.length > 1) throw new Error(`short_id_ambiguous:${sessionId}`);
  }
  return null;
}

/** One shared budget for a whole scheduled-delivery registration: route
 * resolution, policy gate, target lookup and the durable register. Separate
 * short clocks per phase turned slow-but-alive lookups (heavy host load,
 * event-loop stalls) into hard registration failures, so the phases share one
 * deadline that still answers inside the caller's MCP request timeout. */
const SCHEDULED_DELIVERY_DEADLINE_MS = 45_000;

/** Deadline for a scheduled-delivery registration that starts now. */
export function scheduledDeliveryDeadline(startedAt: number = Date.now()): number {
  return startedAt + SCHEDULED_DELIVERY_DEADLINE_MS;
}

/** Bound read-only target resolution before a durable schedule is registered.
 * A timeout is retryable by design: the exact same call is safe to repeat,
 * because a stable inputId (or the schedule fingerprint) deduplicates. */
export async function boundedScheduledTarget<T>(
  read: Promise<T>,
  deadlineAt: number = scheduledDeliveryDeadline(),
  timeoutMessage = "session_lookup_timeout: scheduled delivery was not registered; the target lookup was slow, so nothing was registered — the exact same call is safe to retry",
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const remaining = deadlineAt - Date.now();
    if (remaining <= 0) throw new Error(timeoutMessage);
    return await Promise.race([read, new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error(timeoutMessage)), remaining);
    })]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

async function isInsideWorkspace(workspaceRoot: string, sessionCwd: string): Promise<boolean> {
  let resolvedRoot: string;
  let resolvedCwd: string;
  try {
    [resolvedRoot, resolvedCwd] = await Promise.all([realpath(workspaceRoot), realpath(sessionCwd)]);
  } catch {
    return false;
  }
  const path = relative(resolvedRoot, resolvedCwd);
  return path === "" || (!path.startsWith("..") && !path.includes(`..${sep}`));
}

async function exportRawLineage(
  adapter: HarnessAdapter,
  target: AgentSession,
  archive: TranscriptArchive,
  limit = 50,
  signal?: AbortSignal,
): Promise<{ archive: TranscriptArchiveResult; targetRaw: ArchivedTranscript["raw"] } | null> {
  throwIfAborted(signal);
  const isVirtualBrowser = (session: AgentSession) => (session.harness === "chatgpt" || session.harness === "zai") && session.meta?.browserProvider === session.harness;
  if (!adapter.getRawTranscript || (target.harness !== "codex" && !isVirtualBrowser(target) && !await isInsideWorkspace(archive.workspaceRoot, target.cwd))) return null;
  const visited = new Set<string>();
  const related: ArchivedTranscript[] = [];
  const excluded: TranscriptArchiveResult["excluded"] = [];

  const capture = async (session: AgentSession, targetSession = false): Promise<ArchivedTranscript | null> => {
    throwIfAborted(signal);
    const key = `${session.harness}:${session.id}`;
    if (visited.has(key)) return null;
    visited.add(key);
    if (session.harness !== target.harness) {
      excluded.push({ harness: session.harness, sessionId: session.id, reason: "foreign_harness" });
      return null;
    }
    if (!(targetSession && session.harness === "codex") && !isVirtualBrowser(session) && !await isInsideWorkspace(archive.workspaceRoot, session.cwd)) {
      excluded.push({ harness: session.harness, sessionId: session.id, reason: "outside_workspace" });
      return null;
    }
    if (visited.size > limit) {
      excluded.push({ harness: session.harness, sessionId: session.id, reason: "lineage_limit" });
      return null;
    }
    const raw = await adapter.getRawTranscript!(session.id, signal);
    throwIfAborted(signal);
    if (!raw) {
      excluded.push({ harness: session.harness, sessionId: session.id, reason: "raw_unavailable" });
      return null;
    }
    const snapshot = { harness: session.harness, sessionId: session.id, cwd: isVirtualBrowser(session) ? archive.workspaceRoot : session.cwd, raw };
    if (!targetSession) related.push(snapshot);
    if (adapter.getParent) {
      try {
        const parent = await adapter.getParent(session.id);
        throwIfAborted(signal);
        if (parent) await capture(parent);
      } catch { /* archival of the target remains useful */ }
    }
    if (adapter.listChildren) {
      try {
        const children = await adapter.listChildren(session.id);
        throwIfAborted(signal);
        for (const child of children) await capture(child);
      } catch { /* archival of the target remains useful */ }
    }
    return snapshot;
  };

  const snapshot = await capture(target, true);
  return snapshot ? { archive: await archive.exportLineage({ target: snapshot, related, excluded, allowTargetOutsideWorkspace: target.harness === "codex" }, signal), targetRaw: snapshot.raw } : null;
}

export interface ListAgentsResult {
  sessions: AgentSession[];
  total: number;
  limited: boolean;
  filters: { harness: string; status: string; maxAge?: number; folder?: string; hostId?: string; includeLastMessage: boolean; query?: string; offset?: number };
  complete: boolean;
  unavailable: Array<{ harness: string; error: string }>;
}

export async function listAgentsResult(
  adapters: Map<string, HarnessAdapter>,
  args: unknown,
  options?: { discoveryTimeoutMs?: number },
): Promise<ListAgentsResult> {
  const parsed = ListAgentsSchema.parse(args);
  const discovered: AgentSession[] = [];

  const targets =
    parsed.harness === "all"
      ? [...adapters.values()]
      : [adapters.get(parsed.harness)].filter(Boolean) as HarnessAdapter[];

  const unavailable: Array<{harness: string; error: string}> = [];
  let discoveryLimited = false;
  const discoveryTimeoutMs=options?.discoveryTimeoutMs??meshDiscoveryTimeoutMs();
  await Promise.all(targets.map(async adapter => {
    if (adapter.lazyStart && !adapter.lazyDiscovery && adapter.isReady && !adapter.isReady()) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const sessions = await Promise.race([
        adapter.listSessions({limit:parsed.query || parsed.offset ? 5000 : parsed.limit,...(adapter.type === "opencode" && parsed.folder ? {cwd:expandPath(parsed.folder)} : {})}),
        new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error(`Discovery exceeded ${discoveryTimeoutMs} ms`)), discoveryTimeoutMs); }),
      ]);
      discovered.push(...sessions);
      if ((parsed.query || parsed.offset) && sessions.length >= (adapter.type === "opencode" ? 500 : 5000)) discoveryLimited = true;
      const receipt = adapter.getSessionSnapshotReceipt?.();
      if (receipt?.reason === "bounded_native_page") discoveryLimited = true;
      else if (receipt && !receipt.exhaustive) unavailable.push({harness:adapter.type,error:receipt.reason || "Incomplete native discovery"});
    } catch (error) {
      unavailable.push({harness:adapter.type,error:error instanceof Error ? error.message : String(error)});
    } finally { if (timer) clearTimeout(timer); }
  }));

  // The declared work target is the effective machine and directory of a
  // session. One read of the ledger covers the whole list, so a long list of
  // sessions does not turn into thousands of reads.
  const declaredPlaces = await coordinationNotes.activeWorkspaceObservations(discovered.map((session) => session.id));
  const allSessions: AgentSession[] = discovered.map((session) => {
    const declared = declaredPlaces.get(session.id);
    const activeCwd = declared?.cwd;
    const hostId = declared?.hostId ?? session.hostId ?? hostname();
    const projected = activeCwd
      ? {...session, cwd:activeCwd, hostId, meta:{...session.meta,launchCwd:session.meta?.launchCwd??session.cwd,activeCwd,workspaceHostId:hostId,workspaceExpiresAt:declared?.expiresAt,projectSource:declared?.source??"coordination_activity"}}
      : {...session, hostId};
    // The stored project, goal and stage travel with the session metadata.
    // The short id travels with the row so MCP callers can reference the chat.
    return { ...withSessionLabelMeta(projected), shortId: sessionShortId(session.harness, session.id) };
  });

  // Filter by status
  let filtered = allSessions;
  if (parsed.status !== "all") {
    filtered = filtered.filter((s) => s.status === parsed.status);
  }

  // Filter by maxAge (session age in seconds)
  if (parsed.maxAge !== undefined && parsed.maxAge > 0) {
    const cutoff = Date.now() - parsed.maxAge * 1000;
    filtered = filtered.filter((s) => {
      const lastActive = new Date(s.lastActivity).getTime();
      return lastActive >= cutoff;
    });
  }

  // Filter by folder (CWD prefix)
  if (parsed.folder) {
    const normalizedFolder = expandPath(parsed.folder);
    filtered = filtered.filter((s) => {
      const normalizedCwd = expandPath(s.cwd);
      return normalizedCwd === normalizedFolder || normalizedCwd.startsWith(normalizedFolder.replace(/\/$/, "") + "/");
    });
  }

  // Filter by machine. A session belongs to the machine it currently works on:
  // the declared machine when there is one, the native machine otherwise. The
  // filter reads the same value the answer carries, so the two never disagree.
  if (parsed.hostId) {
    const wanted = normalizeHostId(parsed.hostId, hostname()).toLowerCase();
    filtered = filtered.filter((s) => (s.hostId ?? "").toLowerCase() === wanted);
  }

  if (parsed.query) {
    const needle = parsed.query.toLocaleLowerCase();
    filtered = filtered.filter(s => [s.id, s.title, s.cwd].some(v => v.toLocaleLowerCase().includes(needle)));
  }
  // Sort by last activity
  filtered.sort((a, b) => new Date(b.lastActivity).getTime() - new Date(a.lastActivity).getTime());

  const limited = filtered.slice(parsed.offset, parsed.offset + parsed.limit);

  return {
    complete: unavailable.length === 0 && !discoveryLimited, unavailable,
    sessions: limited.map((session,index) => {
      const {lastMessage, ...rest} = session;
      return {...rest, ...(parsed.includeLastMessage && index < 5 && lastMessage ? {lastMessage:lastMessage.slice(0,160)} : {})};
    }),
    total: filtered.length,
    limited: filtered.length > parsed.offset + parsed.limit || discoveryLimited,
    filters: { harness: parsed.harness, status: parsed.status, ...(parsed.maxAge !== undefined ? { maxAge: parsed.maxAge } : {}), ...(parsed.folder ? { folder: parsed.folder } : {}), ...(parsed.hostId ? { hostId: normalizeHostId(parsed.hostId, hostname()) } : {}), ...(parsed.query ? { query: parsed.query } : {}), ...(parsed.offset ? { offset: parsed.offset } : {}), includeLastMessage: parsed.includeLastMessage },
  };
}

export function formatListAgentsResult(result: ListAgentsResult): string {
  const parsed = result.filters;
  if (result.sessions.length === 0) {
    const filters: string[] = [];
    if (parsed.harness !== "all") filters.push(`harness=${parsed.harness}`);
    if (parsed.status !== "all") filters.push(`status=${parsed.status}`);
    if (parsed.maxAge) filters.push(`maxAge=${parsed.maxAge}s`);
    if (parsed.folder) filters.push(`folder=${parsed.folder}`);
    const filterStr = filters.length > 0 ? ` with filters: ${filters.join(", ")}` : "";
    return `${result.complete ? "No agent sessions found" : "Discovery incomplete; no matching sessions confirmed"}${filterStr}.${result.unavailable.map(x=>` ${x.harness}: ${x.error}`).join("")}`;
  }
  return [
    `Found ${result.total} session(s)${parsed.harness !== "all" ? ` on ${parsed.harness}` : ""}${parsed.status !== "all" ? ` with status '${parsed.status}'` : ""}${parsed.maxAge ? ` from last ${formatDuration(parsed.maxAge)}` : ""}${parsed.folder ? ` under ${parsed.folder}` : ""}:`,
    "",
    ...result.sessions.map((session, index) => `[${session.harness}] ${session.id} | ${session.status} | ${session.title.slice(0,100)} | ${session.cwd}${parsed.includeLastMessage && index < 5 && session.lastMessage ? ` | ${session.lastMessage.slice(0,160)}` : ""}`),
    ...result.unavailable.map(x => `Incomplete: ${x.harness}: ${x.error}`),
    "",
    result.limited ? `More sessions may exist; increase limit or use an exact session ID` : "",
  ].join("\n");
}

export async function handleListAgents(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<string> {
  return formatListAgentsResult(await listAgentsResult(adapters, args));
}

/**
 * Return a human-readable, read-only Git worktree ownership audit.
 */
export async function handleAuditWorktrees(args: unknown): Promise<string> {
  const parsed = AuditWorktreesSchema.parse(args);
  const entries = await auditWorktrees(expandPath(parsed.repoPath), parsed.includeClean);
  if (entries.length === 0) return "No dirty, locked, or actively owned worktrees found.";

  const lines = [`Worktree audit for ${expandPath(parsed.repoPath)}:`, ""];
  for (const entry of entries) {
    const labels = [entry.dirtyFiles.length > 0 ? `dirty=${entry.dirtyFiles.length}` : "clean"];
    if (entry.lock) {
      const pidLabel = entry.lock.pid === undefined ? "no pid" : `pid=${entry.lock.pid} ${entry.lock.pidStatus}`;
      labels.push(`locked (${pidLabel})`);
    }
    lines.push(`${entry.path} [${entry.branch || "detached"}] ${labels.join(", ")}`);
    if (entry.dirtyFiles.length > 0) {
      lines.push(`  Files: ${entry.dirtyFiles.join(", ")}`);
    }
    if (entry.lock?.reason) lines.push(`  Lock reason: ${entry.lock.reason}`);
    if (entry.activeAgents.length === 0) {
      lines.push("  Active harness processes: none");
    } else {
      for (const process of entry.activeAgents) {
        lines.push(`  Active ${process.harness}: pid=${process.pid} cwd=${process.cwd} cmd=${process.command}`);
      }
    }
  }
  return lines.join("\n");
}

/**
 * Every emitted session names the machine it works on. A session that arrives
 * without an identity (an older peer, a native view that predates the field)
 * belongs to the machine that received it.
 */
export function withSessionHost(session: AgentSession): AgentSession {
  return session.hostId ? session : { ...session, hostId: hostname() };
}

export async function agentInfoResult(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<AgentSession | null> {
  const parsed = AgentInfoSchema.parse(args);
  // A fleet read must never activate a cold lazy runtime: only an adapter
  // with a native existing-owner read seam may answer before it is ready.
  for (const name of parsed.harness ? [parsed.harness] : [...adapters.keys()]) {
    const adapter = adapters.get(name) as (HarnessAdapter & { nativeReadWithoutActivation?: boolean }) | undefined;
    if (adapter?.lazyStart && !adapter.nativeReadWithoutActivation && (!adapter.isReady || !adapter.isReady())) throw new Error("fleet_session_native_not_ready");
  }
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  let session = found ? await found.adapter.getSession(found.session.id, {includeMetrics:true}) : null;
  // A persisted Codex transcript can be idle while the connected app-server
  // still owns an exact in-progress turn. Reuse its existing bounded active
  // projection only when the direct read has no native turn identity.
  if (session?.harness === "codex"
    && session.status === "idle"
    && session.needsPermission !== true
    && session.meta?.humanStopHeld !== true
    && typeof session.meta?.activeTurnId !== "string"
    && !(session.meta?.nativeLastTurn && typeof session.meta.nativeLastTurn === "object"
      && typeof (session.meta.nativeLastTurn as Record<string, unknown>).turnId === "string")) {
    const held = async () => session!.meta?.humanStopHeld === true
      || await getHumanStopStore().isHeld("codex", session!.id).catch(() => true);
    if (await held()) {
      session = {...session, meta: {...session.meta, humanStopHeld: true}};
    } else {
      if (found) {
        try {
          const active = await readExactCodexActiveSession(found.adapter, session.id);
          if (active) {
            if (await held()) session = {...session, meta: {...session.meta, humanStopHeld: true}};
            else session = {...session, status: "running", needsPermission: session.needsPermission,
              meta: {...session.meta, ...active.meta}};
          }
        } catch { /* Keep the exact direct read when the bounded native read is unavailable. */ }
      }
    }
  }
  return session ? withSessionLabelMeta(withSessionHost(session)) : null;
}

export async function handleAgentInfo(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<string> {
  const parsed = AgentInfoSchema.parse(args);
  const session = await agentInfoResult(adapters, parsed);
  return session ? formatSession(session, true) : `Session '${parsed.sessionId}' not found.`;
}

export async function findParentResult(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<{ session: AgentSession | null; parent: AgentSession | null; supported: boolean; error?: string }> {
  const parsed = FindParentSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return { session: null, parent: null, supported: false };
  if (!found.adapter.getParent) return { session: withSessionHost(found.session), parent: null, supported: false };
  try {
    const parent = await found.adapter.getParent(parsed.sessionId);
    return { session: withSessionHost(found.session), parent: parent ? withSessionHost(parent) : null, supported: true };
  } catch (error) {
    return { session: withSessionHost(found.session), parent: null, supported: false, error: error instanceof Error ? error.message : "Native parent lineage could not be verified" };
  }
}

export function formatFindParentResult(sessionId: string, result: { session: AgentSession | null; parent: AgentSession | null; supported: boolean; error?: string }): string {
  if (!result.session) return `Session '${sessionId}' not found.`;
  if (!result.supported) return result.error
    ? "Native parent lineage for [" + result.session.harness + "] " + sessionId + " could not be verified: " + result.error
    : `Finding a parent is not supported by the ${result.session.harness} adapter.`;
  if (!result.parent) return `No parent found for [${result.session.harness}] ${sessionId}.`;
  return [`Parent of [${result.session.harness}] ${sessionId}:`, "", formatSession(result.parent, true)].join("\n");
}

export async function handleFindParent(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<string> {
  const parsed = FindParentSchema.parse(args);
  const result = await findParentResult(adapters, parsed);
  return formatFindParentResult(parsed.sessionId, result);
}

export async function listChildrenResult(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<{ session: AgentSession | null; children: AgentSession[]; supported: boolean; error?: string }> {
  const parsed = ListChildrenSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return { session: null, children: [], supported: false };
  if (!found.adapter.listChildren) {
    const registered = await registeredChildren(adapters, { harness: parsed.harness ?? found.session.harness, nativeSessionId: parsed.sessionId });
    return { session: withSessionHost(found.session), children: registered.map(withSessionHost), supported: true };
  }
  try {
    const nativeChildren = await found.adapter.listChildren(parsed.sessionId);
    const registered = await registeredChildren(adapters, { harness: parsed.harness ?? found.session.harness, nativeSessionId: parsed.sessionId });
    const children = [...nativeChildren, ...registered].filter((child, index, all) => all.findIndex(item => item.id === child.id && item.harness === child.harness) === index);
    return { session: withSessionHost(found.session), children: children.map((child) => withSessionHost(child)), supported: true };
  } catch (error) {
    return { session: withSessionHost(found.session), children: [], supported: false, error: error instanceof Error ? error.message : "Native child lineage could not be verified" };
  }
}

export function formatListChildrenResult(sessionId: string, result: { session: AgentSession | null; children: AgentSession[]; supported: boolean; error?: string }): string {
  if (!result.session) return `Session '${sessionId}' not found.`;
  if (!result.supported) return result.error
    ? "Native child lineage for [" + result.session.harness + "] " + sessionId + " could not be verified: " + result.error
    : `Listing children is not supported by the ${result.session.harness} adapter.`;
  if (result.children.length === 0) return `No children found for [${result.session.harness}] ${sessionId}.`;
  return [`Children of [${result.session.harness}] ${sessionId} (${result.children.length}):`, "", ...result.children.map((child) => formatSession(child, true))].join("\n");
}

export async function handleListChildren(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<string> {
  const parsed = ListChildrenSchema.parse(args);
  const result = await listChildrenResult(adapters, parsed);
  return formatListChildrenResult(parsed.sessionId, result);
}

/** Export raw adapter-owned transcript material and return only its navigation card. */
export async function handleExportTranscript(
  adapters: Map<string, HarnessAdapter>,
  args: unknown,
  archive: TranscriptArchive = transcriptArchiveFromEnvironment(),
  signal?: AbortSignal,
): Promise<string> {
  throwIfAborted(signal);
  const parsed = ExportTranscriptSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return `Session '${parsed.sessionId}' not found.`;
  if (!found.adapter.getRawTranscript) {
    return `Raw transcript export is not supported by the ${found.adapter.name} adapter.`;
  }
  try {
    const outcome = await exportRawLineage(found.adapter, found.session, archive, 50, signal);
    if (!outcome) return `Raw transcript unavailable for [${found.session.harness}] ${parsed.sessionId} within the MCP process CWD.`;
    if (parsed.format) {
      let records: unknown[];
      let sourceTruncated = false;
      if (parsed.format === "messages") {
        const page = await found.adapter.getSessionMessagesPage?.(found.session.id, 5000);
        if (page && page.sessionId !== found.session.id) throw new Error("transcript_page_identity_mismatch");
        const messages = page?.messages ?? await found.adapter.getSessionMessages?.(found.session.id, 5000);
        if (!messages) return `Structured messages are unavailable. Full raw transcript: ${outcome.archive.targetPath}`;
        records = messages;
        sourceTruncated = !page?.complete;
      } else {
        records = Buffer.from(outcome.targetRaw.bytes).toString("utf8").split("\n");
        if (records.at(-1) === "") records.pop();
      }
      if (parsed.tail && records.length > parsed.tail) { records = records.slice(-parsed.tail); sourceTruncated = true; }
      const total = records.length;
      const page = records.slice(parsed.offset, parsed.offset + parsed.limit);
      const selected: unknown[] = [];
      let truncated = sourceTruncated || parsed.offset > 0 || parsed.offset + page.length < total || !outcome.targetRaw.complete;
      for (const item of page) {
        const candidate = [...selected, item];
        if (Buffer.byteLength(JSON.stringify(candidate), "utf8") > parsed.maxBytes - 512) { truncated = true; break; }
        selected.push(item);
      }
      return JSON.stringify({format:parsed.format,records:selected,offset:parsed.offset,total,truncated,fullPath:outcome.archive.targetPath});
    }
    const target = outcome.archive.exported.find((entry) => entry.path === outcome.archive.targetPath);
    return buildTranscriptArchiveCard({
      targetPath: outcome.archive.targetPath,
      manifestPath: outcome.archive.manifestPath,
      sessionId: parsed.sessionId,
      complete: target?.complete ?? false,
    });
  } catch (error) {
    if (signal?.aborted) throw error;
    return `Raw transcript export failed: ${(error as Error).message}`;
  }
}

export async function handleSendMessage(adapters: Map<string, HarnessAdapter>, args: unknown, userMessageDelivery?: UserMessageDelivery, trustedIngress?: TrustedMeshIngress, onTargetResolved?: (session: AgentSession) => void): Promise<string> {
  const parsed = SendMessageSchema.parse(args);
  if (parsed.meshSender && parsed.humanRequested) throw new Error("Automatic mesh sender cannot claim humanRequested");
  if (parsed.humanRequested) return sendMessageOnce(adapters, parsed, userMessageDelivery, trustedIngress, onTargetResolved);
  return deliveryBudgetFor(adapters).run({
    target: `${parsed.harness || "auto"}:${parsed.sessionId}`,
    sender: parsed.meshSender ? `mesh:${JSON.stringify([parsed.meshSender.hostId,parsed.meshSender.harness,parsed.meshSender.nativeSessionId])}` : `${parsed.fromHarness || "auto"}:${parsed.fromSessionId || "unknown"}`,
    inputId: parsed.inputId, message: parsed.message,
  }, () => sendMessageOnce(adapters, parsed, userMessageDelivery, trustedIngress, onTargetResolved));
}

export async function handleReadMessage(args: unknown): Promise<string> {
  const parsed = z.object({ messageId: z.string(), offset: z.number().int().min(0).optional(), limit: z.number().int().min(1).max(8000).optional() }).parse(args);
  const page = await readLongMessage(parsed);
  const {sha256: _privateDigest, ...compact} = page;
  return JSON.stringify(parsed.messageId.length < 64 ? compact : page);
}

export async function handleSaveMessageToFile(args: unknown): Promise<{ path: string; sha256?: string; bytes: number; host: { name: string; note?: string } }> {
  const parsed = SaveMessageToFileSchema.parse(args);
  return saveLongMessageToWorkspace(parsed);
}

async function sendMessageOnce(
  adapters: Map<string, HarnessAdapter>,
  args: unknown,
  userMessageDelivery?: UserMessageDelivery,
  trustedIngress?: TrustedMeshIngress,
  onTargetResolved?: (session: AgentSession) => void,
): Promise<string> {
  const parsed = SendMessageSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return `Session '${parsed.sessionId}' not found.`;
  onTargetResolved?.(found.session);
  parsed.inputId ??= createHash("sha256").update(JSON.stringify({
    hostId: found.session.hostId ?? "unknown", harness: found.session.harness, sessionId: found.session.id,
    mode: parsed.mode, message: parsed.message, humanRequested: parsed.humanRequested === true,
  })).digest("hex");
  if (!parsed.humanRequested) {
    // The owner-level automation lever: this tool delivers straight to the
    // native adapter, so the lever is checked here too. A run a person
    // started keeps working.
    const disarm = await automationDisarmDecisionWithWork(
      AutomationDisarmStore.forRuntime(),
      async () => [sessionWorkKey(found.session.harness, found.session.title, found.session.cwd)],
      "automation",
    );
    if (!disarm.allowed) return disarm.reason ?? "Автоматический запуск запрещён владельцем.";
    const prior = await previousCoordinationReceipt(found.adapter,parsed.sessionId,parsed.inputId);
    if (prior) return prior;
  }
  if (await automaticDeliveryHeld(found.session, parsed.humanRequested, found.adapter)) return HUMAN_STOP_MESSAGE;
  if (parsed.humanRequested && found.session.harness === "minimax-code" && parsed.mode !== "queue") {
    if (!userMessageDelivery || !found.session.hostId) {
      return JSON.stringify({ ok: false, delivery: "not_attempted", activated: false, error: "MiniMax Herder execution policy could not be checked; message was not sent." });
    }
    let policy;
    try {
      policy = await userMessageDelivery.getMinimaxExecPolicy({ hostId: found.session.hostId, harness: "minimax-code", sessionId: parsed.sessionId });
    } catch {
      return JSON.stringify({ ok: false, delivery: "not_attempted", activated: false, error: "MiniMax Herder execution policy is unavailable; message was not sent." });
    }
    if (policy.mode !== "unset") {
      return JSON.stringify({ ok: false, delivery: "not_attempted", activated: false,
        error: "The configured MiniMax policy applies only to queued exact-session CLI fallback; steer/sync was not sent." });
    }
  }
  if (!parsed.humanRequested && parsed.mode === "steer" && !isCoordinationActive(found.session)) {
    return JSON.stringify({
      ok: false, sessionId: found.session.id, harness: found.session.harness, inputId: parsed.inputId,
      delivery: "not_attempted", reason: "inactive_requires_queue", activated: false,
      nextAction: { mode: "queue", instruction: "Send once with mode=queue to deliver this task to the inactive session." },
    });
  }

  const provenanceHeader = parsed.humanRequested
    ? "Поручение пользователя, переданное агентом" + (parsed.fromSessionId ? `\n${await buildMessageProvenanceHeader(adapters, parsed, found.session)}` : "")
    : parsed.meshSender
    ? `🤖 ${parsed.meshSender.harness}@${parsed.meshSender.hostId} ${parsed.meshSender.nativeSessionId}`
    : await buildMessageProvenanceHeader(adapters, parsed, found.session);
  const deliveredBody = parsed.message;
  const baseMessage = `${provenanceHeader}\n\n${deliveredBody}`;
  // Human queue-mode sends wait for the current turn and are the deliveries a
  // Herder restart can interrupt hours later: park durably first, so the deferred
  // sweeper still delivers the message if this job dies before admission. Paths
  // without the shared durable delivery must not park.
  const parksQueueMessage = parsed.humanRequested === true && parsed.mode === "queue"
    && found.session.harness !== "minimax-code" && Boolean(userMessageDelivery);
  const pending = parksQueueMessage
    ? await parkForDelivery(found.session.harness, parsed.sessionId, baseMessage)
    : await withDeferred(parsed.sessionId, baseMessage);
  const injected = await coordinationNotes.inject(found.session, pending.message);
  const injectedMessage = parsed.humanRequested ? injected : await compactAutomaticMessage(injected, parsed.message);
  if (await automaticDeliveryHeld(found.session, false, found.adapter)) return HUMAN_STOP_MESSAGE;
  let result;
  if (parsed.humanRequested && found.session.harness === "minimax-code" && parsed.mode === "queue") {
    if (!userMessageDelivery) return JSON.stringify({ ok: false, delivery: "not_attempted", activated: false, inputId: parsed.inputId, error: "Durable human delivery queue is unavailable" });
    const route: UserMessageRoute = {
      adapter: found.adapter,
      supervisor: { sendMessage: (_harness, sessionId, sendOptions) => found.adapter.sendMessage(sessionId, sendOptions) },
    };
    const receipt = await userMessageDelivery.submitMinimaxExecPolicy({ harness: found.session.harness, sessionId: parsed.sessionId, inputId: parsed.inputId, message: injectedMessage, mode: "queue" }, route);
    if (receipt.delivery === "deferred" && receipt.job) {
      return JSON.stringify({ ok: true, delivery: "durable_pending", nativeAdmission: "pending", inputId: parsed.inputId, jobId: receipt.job.id, jobState: receipt.job.state });
    }
    result = receipt;
  } else {
    if (!userMessageDelivery) return JSON.stringify({ ok: false, delivery: "not_attempted", inputId: parsed.inputId,
      nonRetryable: true, error: "Shared durable message delivery is unavailable; message was not sent." });
    const route: UserMessageRoute = {
      adapter: found.adapter,
      supervisor: { sendMessage: (_harness, sessionId, sendOptions) => parsed.humanRequested
        ? found.adapter.sendMessage(sessionId, sendOptions)
        : parsed.mode === "steer"
          ? sendCurrentTurnOnly(found.adapter, sessionId, sendOptions)
          : found.adapter.sendMessage(sessionId, sendOptions) },
    };
    const deliveryInput = { harness: found.session.harness, sessionId: parsed.sessionId, inputId: parsed.inputId,
      message: injectedMessage, mode: parsed.mode };
    try {
      result = parsed.humanRequested
        ? found.session.harness === "minimax-code"
          ? await userMessageDelivery.submitMinimaxExecPolicy(deliveryInput, route)
          : userMessageDelivery.submit(deliveryInput, route)
        : await userMessageDelivery.submitAgent(deliveryInput, {
          hostId: parsed.meshSender?.hostId ?? hostname(),
          harness: parsed.meshSender?.harness ?? parsed.fromHarness ?? "unknown",
          nativeSessionId: parsed.meshSender?.nativeSessionId ?? parsed.fromSessionId ?? "unknown",
        }, trustedIngress, route);
    } catch (error) {
      return JSON.stringify({ ok: false, delivery: "not_attempted", inputId: parsed.inputId, nonRetryable: true,
        error: error instanceof Error ? error.message : String(error) });
    }
  }
  if (result.notSubmitted) return result.error?.startsWith('skipped_inactive') ? skippedCoordination(found.session)
    : JSON.stringify({ok:false,delivery:'not_attempted',activated:false,error:result.error});

  if (result.ok) {
    if (result.admissionKind !== "current_turn_context" && pending.ids.length) {
      try { await deferredMessages.remove(pending.ids); }
      catch (error) { console.error(`[agent-herder] accepted delivery cleanup failed for ${parsed.sessionId}: ${error instanceof Error ? error.message : String(error)}`); }
    }
    const receipt = result.admitted && (result.turnId || result.inputId)
      ? `\n${result.admissionKind === "current_turn_context" ? "Current-turn context reservation" : "Native admission"} receipt: ${JSON.stringify({ admitted: true,
        ...(result.turnId ? { turnId: result.turnId } : {}),
        ...(result.inputId ? { inputId: result.inputId } : {}) })}` : "";
    if (result.pending) {
      return result.admissionKind === "current_turn_context"
        ? `Message reserved for the current turn of [${found.session.harness}] ${parsed.sessionId}; model observation is not yet confirmed.${receipt}`
        : `Message accepted by [${found.session.harness}] ${parsed.sessionId}; native turn start is still being verified.${receipt}`;
    }
    const modeLabel = parsed.mode === "queue" ? " (queued)" : parsed.mode === "steer" ? " (steering)" : " (sync)";
    return `Message sent to [${found.session.harness}] ${parsed.sessionId}${modeLabel}.${receipt}`;
  }
  if ((result.admitted || result.admissionUnknown) && result.nonRetryable) {
    if (result.admissionKind !== "current_turn_context" && pending.ids.length) {
      try { await deferredMessages.remove(pending.ids); }
      catch (error) { console.error(`[agent-herder] admitted-failure cleanup failed for ${parsed.sessionId}: ${error instanceof Error ? error.message : String(error)}`); }
    }
    return `Native delivery to [${found.session.harness}] ${parsed.sessionId} cannot be replayed safely (${result.admitted ? "accepted" : "receipt unknown"}): ${result.error || "unknown native failure"}`;
  }
  if (parsed.humanRequested && !result.nonRetryable && isBusyCodexWriter(found.session.harness, result.error)) {
    await deferredMessages.add(parsed.sessionId, baseMessage);
    return `Message deferred for [${found.session.harness}] ${parsed.sessionId}; the native hook will inject it at the next safe turn boundary.`;
  }
  return `Failed to send message: ${result.error}`;
}

export async function handleCreateSession(
  adapters: Map<string, HarnessAdapter>,
  args: unknown,
): Promise<string> {
  const parsed = CreateSessionSchema.parse(args);
  const result = await createNamedSession(adapters, parsed);
  if (parsed.sender && result.sessionId) {
    await rememberSessionParent(parsed.harness, result.sessionId, parsed.sender).catch(() => undefined);
  }
  return JSON.stringify(result);
}

export async function handleNewOrResume(
  adapters: Map<string, HarnessAdapter>,
  args: unknown,
): Promise<string> {
  const parsed = NewOrResumeSchema.parse(args);
  const message = parsed.humanRequested ? parsed.message : await compactAutomaticMessage(parsed.message);
  const inputId = parsed.inputId ?? (parsed.humanRequested ? undefined : createHash("sha256").update(parsed.message).digest("hex"));
  const result = await newOrResumeNamedSession(adapters, { ...parsed, message, inputId });
  return JSON.stringify(result);
}

export async function handleDeliver(adapters: Map<string, HarnessAdapter>, args: unknown, externalRecorder?: ExternalDeliveryRecorder): Promise<string> {
  const parsed = DeliverSchema.parse(args);
  if (parsed.deliverIn !== undefined || parsed.deliverAt !== undefined) throw new Error("scheduled_delivery_wrong_path: scheduled delivery is executed by the deliver tool path, which persists the schedule durably; direct handleDeliver calls must omit deliverIn/deliverAt");
  return deliveryBudgetFor(adapters).run({target: `${parsed.harness || "auto"}:${parsed.sessionId || `${parsed.name}:${parsed.cwd}`}`,
    inputId: parsed.inputId, message: parsed.message}, () => deliverOnce(adapters, parsed, externalRecorder));
}

async function deliverOnce(adapters: Map<string, HarnessAdapter>, args: unknown, externalRecorder?: ExternalDeliveryRecorder): Promise<string> {
  const parsed = DeliverSchema.parse(args);
  const deliveredMessage = parsed.message;
  if (parsed.harness && parsed.harness !== "codex" && (parsed.serviceTier || parsed.reasoningEffort))
    throw new Error("Task settings require a Codex target");
  if (parsed.sessionId) {
    const found = await findSession(adapters, parsed.sessionId, parsed.harness);
    if (!found) return JSON.stringify({ ok:false, delivery:"not_found", activated:false, error:`Session '${parsed.sessionId}' not found.` });
    if (found.adapter.type !== "codex" && (parsed.serviceTier || parsed.reasoningEffort))
      throw new Error("Task settings require a Codex target");
    const prior = await previousCoordinationReceipt(found.adapter,parsed.sessionId,parsed.inputId);
    if (prior) return prior;
    const fresh = await found.adapter.getSession(parsed.sessionId);
    if (!fresh) return JSON.stringify({ok:false,sessionId:parsed.sessionId,delivery:"not_attempted",activated:false,error:"Текущая native-активность не установлена."});
    const activation = parsed.activation ?? 'if_running';
    if (await automaticDeliveryHeld(fresh, false, found.adapter)) return JSON.stringify({ ok: false, delivery: "not_attempted", activated: false, error: HUMAN_STOP_MESSAGE });
    if (activation === "if_running" && !isCoordinationActive(fresh)) return skippedCoordination(fresh);
    if (activation === "defer" && parsed.model && parsed.model !== fresh.model) return JSON.stringify({ok:false,sessionId:fresh.id,delivery:"not_attempted",activated:false,error:"A deferred message cannot preserve a model override; select it explicitly at delivery time"});
    if (activation === "defer" && fresh.status !== "running") { await deferredMessages.add(fresh.id, await compactAutomaticMessage(deliveredMessage)); return JSON.stringify({ ok:true, sessionId:fresh.id, harness:fresh.harness, sessionStatus:fresh.status, delivery:"deferred", activated:false }); }
    const modelError = await selectDeliveryModel(found.adapter,fresh,parsed.model);
    if (modelError) return JSON.stringify({ok:false,sessionId:fresh.id,delivery:"not_attempted",activated:false,error:modelError});
    // A delivery that may wake or start the target parks durably first, so an
    // interrupted job never loses the message; current-turn-only delivery keeps
    // its no-deferred-debt contract.
    const turnModelOverride = Boolean(found.adapter.validateTurnModel && parsed.model);
    const pending = activation !== "if_running" && !turnModelOverride
      ? await parkForDelivery(fresh.harness, fresh.id, deliveredMessage, taskOptions(parsed, parsed.message))
      : await withDeferred(fresh.id, deliveredMessage);
    const injected = await compactAutomaticMessage(await coordinationNotes.inject(fresh, pending.message), parsed.message);
    if (await automaticDeliveryHeld(fresh, false, found.adapter)) return JSON.stringify({ ok: false, delivery: "not_attempted", activated: false, error: HUMAN_STOP_MESSAGE });
    const options = {...taskOptions(parsed, parsed.message),message:injected,model:parsed.model,retainedInboxIds:pending.ids,queue:parsed.mode==="queue",inputId:parsed.inputId ?? createHash("sha256").update(parsed.message).digest("hex"),origin:"automation" as const};
    const sent = activation === 'if_running' ? await sendCurrentTurnOnly(found.adapter,fresh.id,options) : await found.adapter.sendMessage(fresh.id,options);
    if (sent.notSubmitted) return sent.error?.startsWith('skipped_inactive') ? skippedCoordination(fresh)
      : JSON.stringify({ok:false,delivery:'not_attempted',activated:false,error:sent.error});
    if (sent.admissionKind !== "current_turn_context" && (sent.ok || sent.admitted || (sent.admissionUnknown && sent.nonRetryable)) && pending.ids.length) {
      try { await deferredMessages.remove(pending.ids); }
      catch (error) { console.error(`[agent-herder] accepted delivery cleanup failed for ${fresh.id}: ${error instanceof Error ? error.message : String(error)}`); }
    }
    if (!sent.ok && sent.admitted && sent.nonRetryable) {
      return JSON.stringify({ok:false,sessionId:fresh.id,harness:fresh.harness,sessionStatus:fresh.status,delivery:"accepted_failed",activated:false,admitted:true,nonRetryable:true,error:sent.error||"Native turn failed after prompt admission"});
    }
    if (activation !== 'if_running' && !turnModelOverride && !sent.ok && !sent.nonRetryable && isBusyCodexWriter(fresh.harness, sent.error)) {
      await deferredMessages.add(fresh.id, await compactAutomaticMessage(deliveredMessage));
      return JSON.stringify({ok:true,sessionId:fresh.id,harness:fresh.harness,sessionStatus:fresh.status,delivery:"deferred",activated:false});
    }
    const receipt = {
      ...(sent.settingsDecision && {settingsDecision:sent.settingsDecision}),
      ...(parsed.model ? {requestedModel:parsed.model} : {}),
      ...(sent.admissionKind ? {admissionKind:sent.admissionKind} : {}),
      ...(sent.admitted !== undefined ? {admitted:sent.admitted} : {}),
      ...(sent.inputId ? {inputId:sent.inputId} : {}),
      ...(sent.turnId ? {turnId:sent.turnId} : {}),
      ...(sent.admissionUnknown ? {admissionUnknown:true,nonRetryable:true} : {}),
    };
    const outcome = sent.ok
      ? sent.pending
        ? {ok:true,sessionId:fresh.id,harness:fresh.harness,sessionStatus:fresh.status,delivery:"accepted_unconfirmed",activated:false}
        : {ok:true,sessionId:fresh.id,harness:fresh.harness,sessionStatus:fresh.status,delivery:parsed.mode==="queue"?"accepted":"completed",activated:activation !== 'if_running'}
      : {ok:false,sessionId:fresh.id,harness:fresh.harness,sessionStatus:fresh.status,delivery:"failed",activated:false,
        ...(sent.nonRetryable ? {nonRetryable:true} : {}), error:sent.error||"Message delivery failed"};
    const result = {...receipt, ...outcome};
    if (parsed.inputId) externalRecorder?.({harness:fresh.harness,sessionId:fresh.id,inputId:parsed.inputId,message:deliveredMessage,mode:parsed.mode}, result as SendMessageResult);
    return JSON.stringify(result);
  }
  return JSON.stringify(await deliverNamedSession(adapters,{...taskOptions(parsed, parsed.message),harness:parsed.harness!,name:parsed.name!,cwd:parsed.cwd!,message:await compactAutomaticMessage(deliveredMessage),inputId:parsed.inputId ?? createHash("sha256").update(parsed.message).digest("hex"),create:parsed.create,activation:parsed.activation,mode:parsed.mode,model:parsed.model,sourceSessionId:parsed.sourceSessionId,sourceHarness:parsed.sourceHarness,sourceSessions:parsed.sourceSessions}, externalRecorder));
}

/** The admission receipt of one stop: the fleet peer transport reads the same
 * fields the local caller reads, so one command answers both. */
export type StopAgentReceipt = {
  state: "admitted" | "not_attempted" | "unknown";
  held: boolean;
  hostId: string;
  sessionId: string;
  harness?: string;
  reason?: string;
  retryable?: boolean;
  inputId?: string;
};
export type StopAgentOutcome = { text: string; structured: StopAgentReceipt };

function stopAgentText(receipt: StopAgentReceipt): string {
  const label = receipt.harness ? `[${receipt.harness}] ` : "";
  if (receipt.state === "admitted") {
    return receipt.held
      ? `Stopped agent ${label}${receipt.sessionId}.`
      : `Stopped agent ${label}${receipt.sessionId}, but the hold was not recorded: automatic deliveries may still reach this session.`;
  }
  if (receipt.state === "unknown") {
    return `Failed to stop agent ${label}${receipt.sessionId}: the stop is unproven and must not be replayed.`;
  }
  return `Failed to stop agent: ${receipt.reason ?? "native_stop_failed"}`;
}

export async function handleStopAgent(
  adapters: Map<string, HarnessAdapter>,
  args: unknown,
  deps?: { transport?: GptAdminTransport; localHostId?: string; ledgerPath?: string },
): Promise<StopAgentOutcome> {
  const parsed = StopAgentSchema.parse(args);
  const localHostId = deps?.localHostId || hostname();
  const owner = parsed.hostId ? normalizeHostId(parsed.hostId, localHostId) : localHostId;
  // A session of another machine is stopped there, by its own native adapter.
  if (owner !== localHostId) return stopRemoteSession(parsed, owner, deps?.transport);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  const base: StopAgentReceipt = {
    state: "not_attempted",
    held: false,
    hostId: localHostId,
    sessionId: parsed.sessionId,
    ...(found?.session.harness ? { harness: found.session.harness } : {}),
    ...(parsed.inputId ? { inputId: parsed.inputId } : {}),
  };
  if (!found) {
    const structured: StopAgentReceipt = { ...base, reason: "native_session_not_found", retryable: true };
    return { text: `Session '${parsed.sessionId}' not found.`, structured };
  }
  const keyedStop = found.adapter.controlCapabilities?.stableInputIdRequired === true;
  if (keyedStop && !parsed.inputId) {
    const structured = { ...base, reason: "browser_stop_input_id_required", retryable: false };
    return { text: stopAgentText(structured), structured };
  }
  const stopOnce = async (): Promise<StopAgentReceipt> => {
    await holdManualStop(found.session);
    let held = await getHumanStopStore().isHeld(found.session.harness, found.session.id).catch(() => false);
    const stopStartedAt = Date.now();
    let result: Awaited<ReturnType<typeof found.adapter.stopSession>>;
    try {
      result = keyedStop ? await found.adapter.stopSession(parsed.sessionId, parsed.inputId) : await found.adapter.stopSession(parsed.sessionId);
    } catch {
      return { ...base, state: "unknown", held, reason: "native_stop_unknown", retryable: false };
    }
    if (keyedStop) {
      held ||= result.held === true;
      if (result.admissionUnknown) return { ...base, state: "unknown", held, reason: result.error, retryable: false };
    }
    if (result.ok) {
      await projectReleaseLeases.endSession({ hostId: localHostId, harness: found.session.harness, nativeSessionId: parsed.sessionId }, stopStartedAt);
      // Manual stop records a durable handoff but must not wake the stopped session.
      await recordProjectLifecycle({ harness: found.session.harness, sessionId: parsed.sessionId, cwd: found.session.cwd, event: "end", at: new Date(stopStartedAt).toISOString() }).catch(() => undefined);
      return { ...base, state: "admitted", held, reason: held ? "native_session_stopped" : "native_session_stopped_without_hold", retryable: false };
    }
    return { ...base, state: "not_attempted", held, reason: result.error || "native_stop_failed", retryable: !(keyedStop && result.nonRetryable) };
  };
  if (!parsed.inputId) {
    const structured = await stopOnce();
    return { text: stopAgentText(structured), structured };
  }
  // One stable intent stops the session once; an unproven stop keeps its receipt.
  const ledger = new MeshDeliveryLedger(deps?.ledgerPath ?? join(homedir(), ".local/state/agent-herder/harness-mesh-receipts.json"));
  const receipt = await ledger.once(
    { target: { hostId: localHostId, harness: found.session.harness, nativeSessionId: parsed.sessionId }, sender: { hostId: localHostId, harness: found.session.harness, nativeSessionId: parsed.sessionId }, inputId: parsed.inputId, message: "stop" },
    async () => {
      const outcome = await stopOnce();
      const recorded: NativeReceipt & { reason?: string; held?: boolean } = {
        state: outcome.state,
        inputId: parsed.inputId as string,
        retryable: outcome.retryable ?? false,
        ...(outcome.reason ? { reason: outcome.reason } : {}),
        ...(outcome.held !== undefined ? { held: outcome.held } : {}),
      };
      return recorded;
    },
  );
  const state = receipt.state === "admitted" || receipt.state === "not_attempted" || receipt.state === "unknown" ? receipt.state : "unknown";
  const held = (receipt as NativeReceipt & { held?: boolean }).held === true;
  const structured: StopAgentReceipt = { ...base, state, held, ...(receipt.reason ? { reason: receipt.reason } : {}), ...(receipt.retryable !== undefined ? { retryable: receipt.retryable } : {}) };
  return { text: stopAgentText(structured), structured };
}

/**
 * Stop one native session of another machine through the fleet peer transport.
 *
 * The peer answers with the same stop_agent admission receipt its local path
 * produces; the address is checked against the machine the call really
 * reaches, and an unproven stop is reported as such instead of being replayed.
 */
async function stopRemoteSession(
  parsed: z.infer<typeof StopAgentSchema>,
  hostId: string,
  transport?: GptAdminTransport,
): Promise<StopAgentOutcome> {
  const refused = (text: string, reason: string): StopAgentOutcome => ({
    text,
    structured: { state: "not_attempted", held: false, hostId, sessionId: parsed.sessionId, ...(parsed.harness ? { harness: parsed.harness } : {}), reason, retryable: true },
  });
  if (!parsed.harness) return refused(`Session '${parsed.sessionId}' lives on host '${hostId}': name its harness to stop it there.`, "remote_harness_required");
  const peer = transport ?? fleetDirectTransport();
  const inputId = createHash("sha256").update([hostId, parsed.harness, parsed.sessionId].join("|")).digest("hex");
  let reply: Record<string, unknown>;
  try {
    reply = unwrapResult(await peer.call(`mcp:shell:${hostId}:AgentHerder`, "stop_agent", {
      sessionId: parsed.sessionId,
      harness: parsed.harness,
      inputId,
    }));
  } catch (error) {
    return refused(`Failed to stop agent [${parsed.harness}] ${parsed.sessionId} on host '${hostId}': ${error instanceof Error ? error.message : String(error)}`, "remote_stop_unreachable");
  }
  const state = reply.state === "admitted" || reply.state === "unknown" || reply.state === "not_attempted" ? reply.state : "unknown";
  // The hold of the stop is the fence: a session that is stopped but not held
  // is still open to automatic deliveries, and that is said out loud.
  const held = reply.held === true || reply.reason === "native_session_stopped";
  const reason = typeof reply.reason === "string" && reply.reason ? `: ${reply.reason}` : "";
  const structured: StopAgentReceipt = { state, held, hostId, sessionId: parsed.sessionId, harness: parsed.harness, ...(typeof reply.reason === "string" && reply.reason ? { reason: reply.reason } : {}), ...(typeof reply.retryable === "boolean" ? { retryable: reply.retryable } : {}), inputId };
  if (state === "admitted") {
    if (held) return { text: `Stopped agent [${parsed.harness}] ${parsed.sessionId} on host '${hostId}'.`, structured };
    return { text: `Stopped agent [${parsed.harness}] ${parsed.sessionId} on host '${hostId}', but the hold was not recorded there: automatic deliveries may still reach that session.`, structured };
  }
  if (state === "unknown") return { text: `Stop of agent [${parsed.harness}] ${parsed.sessionId} on host '${hostId}' is unproven and must not be replayed.`, structured };
  if (held) return { text: `Agent [${parsed.harness}] ${parsed.sessionId} on host '${hostId}' was held, but the stop failed${reason}`, structured };
  return { text: `Failed to stop agent [${parsed.harness}] ${parsed.sessionId} on host '${hostId}'${reason}`, structured };
}

export async function handleRespondPermission(
  adapters: Map<string, HarnessAdapter>,
  args: unknown
): Promise<string> {
  const parsed = RespondPermissionSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return `Session '${parsed.sessionId}' not found.`;

  const result = await respondToNativePermission(
    found.adapter,
    found.session.harness,
    parsed.sessionId,
    parsed.permissionId,
    parsed.response,
    parsed.remember,
    found.session.hostId,
  );

  if (result.ok) {
    return `Permission ${parsed.permissionId} ${parsed.response}ed for [${found.session.harness}] ${parsed.sessionId}.`;
  }
  return `Failed to respond to permission: ${result.error}`;
}

export async function handleSetPermissions(
  adapters: Map<string, HarnessAdapter>,
  args: unknown
): Promise<string> {
  const parsed = SetPermissionsSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return `Session '${parsed.sessionId}' not found.`;

  const result = await found.adapter.setPermissions(parsed.sessionId, {
    allowedTools: parsed.allowedTools,
    mode: parsed.mode,
  });

  if (result.ok) {
    return `Permissions updated for [${found.session.harness}] ${parsed.sessionId}.`;
  }
  return `Failed to set permissions: ${result.error}`;
}

export async function handleResumeAgent(
  adapters: Map<string, HarnessAdapter>,
  args: unknown
): Promise<string> {
  const parsed = ResumeAgentSchema.parse(args);
  const found = await findSession(adapters, parsed.sessionId, parsed.harness);
  if (!found) return `Session '${parsed.sessionId}' not found.`;
  if (parsed.forceUnlock) {
    if (!parsed.humanRequested) return "Failed to resume: forceUnlock requires humanRequested=true.";
    const harness = parsed.harness ?? found.session.harness;
    const lockPath = join(resolveAutopilotStateDir(), "session-locks", `${createHash("sha256").update(`${harness}:${parsed.sessionId}`).digest("hex")}.lock`);
    if (!await forceUnlock(lockPath)) return `Failed to resume: writer lock is absent or still owned by a live process (${lockPath}).`;
  }
  if (await automaticDeliveryHeld(found.session, parsed.humanRequested, found.adapter)) return HUMAN_STOP_MESSAGE;

  if (found.adapter.resumeSession) {
    const resumed = await found.adapter.resumeSession(parsed.sessionId);
    if (!resumed.ok) return `Failed to resume: ${resumed.error}`;
  }

  if (parsed.message) {
    const injectedMessage = await coordinationNotes.inject(found.session, parsed.message);
    if (await automaticDeliveryHeld(found.session, false, found.adapter)) return HUMAN_STOP_MESSAGE;
    const result = await found.adapter.sendMessage(parsed.sessionId, {
      message: injectedMessage,
      queue: false,
      origin: parsed.humanRequested ? "human" : "automation",
    });
    if (result.admitted && result.nonRetryable) {
      return `Failed to resume: the message was admitted by [${found.session.harness}] ${parsed.sessionId}, but its native turn failed and will not be retried: ${result.error || "unknown native failure"}`;
    }
    if (result.pending) {
      return `Resume message accepted by [${found.session.harness}] ${parsed.sessionId}; native turn start is still being verified.`;
    }
    if (result.ok) {
      return `Resumed agent [${found.session.harness}] ${parsed.sessionId} with message.`;
    }
    return `Failed to resume: ${result.error}`;
  }

  return found.adapter.resumeSession
    ? `Resumed agent [${found.session.harness}] ${parsed.sessionId}.`
    : `Agent [${found.session.harness}] ${parsed.sessionId} is ${found.session.status}. To resume, provide a message to send.`;
}

/**
 * Change the AI model for a harness/session.
 */
export async function handleChangeModel(
  adapters: Map<string, HarnessAdapter>,
  args: unknown
): Promise<string> {
  const parsed = ChangeModelSchema.parse(args);
  const adapter = adapters.get(parsed.harness);
  if (!adapter) return `Harness '${parsed.harness}' is not available.`;

  if (!adapter.changeModel) {
    return `Model changing is not supported by the ${adapter.name} adapter via this interface. ` +
      `For ${parsed.harness}, set the model at session launch time or in config files.`;
  }

  // If sessionId provided, try per-session change
  if (parsed.sessionId) {
    const result = await adapter.changeModel(parsed.sessionId, parsed.model);
    if (result.effectiveSettings) return JSON.stringify(result);
    if (result.ok) {
      return result.error || `Model changed to '${parsed.model}' for session ${parsed.sessionId} on ${adapter.name}.`;
    }
    return `Failed to change model: ${result.error}`;
  }

  // Global change — pass empty sessionId convention
  const result = await adapter.changeModel("", parsed.model);
  if (result.ok) {
    return result.error || `Default model for ${adapter.name} set to '${parsed.model}'.`;
  }
  return `Failed to change model: ${result.error}`;
}

/**
 * List available models for a harness.
 */
export async function listModelsResult(adapters: Map<string, HarnessAdapter>, args: unknown, catalog = createCatalogCache(), enabledHarnesses: readonly string[] = []) {
  const { harness, forceRefresh } = ListModelsSchema.parse(args);
  const targets = harness ? [harness] : [...new Set([...adapters.keys(), ...enabledHarnesses])];
  return Promise.all(targets.map(async key => {
    const adapter = adapters.get(key);
    const result = await catalog(adapter ?? {type: key}, forceRefresh);
    return {
      harness: result.harness, name: adapter?.name ?? key, models: result.models.map(model => model.id),
      source: result.source, observedAtMs: result.observedAtMs, observedAt: new Date(result.observedAtMs).toISOString(),
      error: adapter ? result.error : "Harness adapter is unavailable",
      defaultModel: result.models.find(model => model.isDefault)?.id,
    };
  }));
}

export function formatListModelsResult(results: Awaited<ReturnType<typeof listModelsResult>>): string {
  if (!results.length) return "No harnesses available.";
  return results.map(entry => [
    `### ${entry.name} (${entry.source})`,
    ...(entry.error ? [entry.error] : entry.models.map(id => id === entry.defaultModel ? "→ " + id : "  " + id)),
  ].join("\n")).join("\n\n");
}

export async function handleListModels(adapters: Map<string, HarnessAdapter>, args: unknown): Promise<string> {
  return formatListModelsResult(await listModelsResult(adapters, args));
}

export async function handleBrowserWake(
  service: BrowserWakeService,
  args: unknown,
): Promise<string> {
  const record = await service.wake(args);
  return JSON.stringify(record);
}

// ===== Helpers =====

function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  return `${days}d${hours}h`;
}


/**
 * Schedule a delivery through the durable resume-after service.
 *
 * The schedule is registered, not delayed in-process: a restart re-arms the
 * timer, the wait fires exactly once and is visible through resume_after_status,
 * and resume_after_cancel removes it. The target is resolved to an exact
 * native session at registration time, so a schedule can never fire into a
 * guessed or newly created session.
 */
export async function scheduleDeliver(
  adapters: Map<string, HarnessAdapter>,
  resumeAfter: ResumeAfterBackend | undefined,
  args: unknown,
  deadlineAt: number = scheduledDeliveryDeadline(),
): Promise<string> {
  if (!resumeAfter) throw new Error("scheduled_delivery_unavailable: this runtime has no durable resume-after service");
  const parsed = DeliverSchema.parse(args);
  if (parsed.deliverIn === undefined && parsed.deliverAt === undefined) {
    throw new Error("scheduled_delivery_needs_trigger: provide deliverIn (seconds) or deliverAt (RFC3339)");
  }
  if (parsed.hostId) {
    const owner = normalizeHostId(parsed.hostId, hostname());
    if (owner !== hostname()) {
      throw new Error(`scheduled_delivery_remote_host:${owner}: scheduled delivery supports sessions of this machine; schedule on the owning host instead`);
    }
  }
  if (!parsed.sessionId) {
    throw new Error("scheduled_delivery_needs_session_id: schedule deliveries with an exact sessionId target; named targets are resolved only at immediate delivery time");
  }
  let ref: { harness: string; sessionId: string };
  if (resumeAfter.authority === "canonical") {
    if (parsed.hostId) throw new Error("scheduled_delivery_canonical_host_mapping_required: omit hostId and provide the exact native harness/sessionId tuple");
    if (!parsed.harness) throw new Error("scheduled_delivery_canonical_harness_required: provide the exact native harness");
    ref = { harness: parsed.harness, sessionId: parsed.sessionId };
  } else {
    const found = await boundedScheduledTarget(findSession(adapters, parsed.sessionId, parsed.harness), deadlineAt);
    if (!found) throw new Error(`scheduled_delivery_target_missing: session '${parsed.sessionId}' not found`);
    ref = { harness: found.session.harness, sessionId: found.session.id };
  }
  if (parsed.message.length > 16000) {
    throw new Error("scheduled_delivery_message_too_long: scheduled messages are limited to 16000 characters");
  }
  const trigger = parsed.deliverIn !== undefined
    ? { kind: "delay" as const, delayMs: parsed.deliverIn * 1000 }
    : { kind: "at" as const, at: parsed.deliverAt as string };
  // Stable retry identity: an explicit inputId, otherwise the exact schedule
  // fingerprint. A retried call re-reads the same durable wait instead of
  // scheduling a second copy of the message.
  const requestId = parsed.inputId
    ?? `deliver-scheduled:${createHash("sha256").update(JSON.stringify([ref.harness, ref.sessionId, parsed.message, trigger])).digest("hex").slice(0, 40)}`;
  if (Date.now() >= deadlineAt) throw new Error("scheduled_register_timeout: the request deadline elapsed before registration");
  const wait = await boundedScheduledTarget(
    resumeAfter.register({ owner: ref, message: parsed.message, requestId, trigger }),
    deadlineAt,
    "scheduled_register_timeout: the durable registration was slow, so treat the schedule as not confirmed — the exact same call is safe to retry (an already-registered wait is returned unchanged)",
  );
  if (wait.migration?.retained) {
    return JSON.stringify({ ok: false, scheduled: false, waitId: wait.id, state: wait.state,
      retained: true, reason: "canonical_legacy_wait_retained", migration: wait.migration });
  }
  if (wait.state !== "waiting") {
    return JSON.stringify({ ok: false, scheduled: false, waitId: wait.id, state: wait.state, reason: wait.reason ?? "the wait did not enter the waiting state" });
  }
  return JSON.stringify({
    ok: true,
    scheduled: true,
    waitId: wait.id,
    owner: wait.owner,
    deliverAt: wait.scheduledAt ?? null,
    requestId,
    status: "resume_after_status",
    cancel: "resume_after_cancel",
  });
}
