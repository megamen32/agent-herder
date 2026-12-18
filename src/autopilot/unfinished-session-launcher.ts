import { nextQuotaProbeMs, quotaBackoffMs } from "../core/autopilot/quota-probe.js";
import { installedLocalRecovery } from "../host-local-recovery.js";
import { processWaitBlocks, type ProcessWaitSource } from "../process-wait-gate.js";
import { probeRecoveryModelQuota, type RecoveryModelQuota } from "../model-quota.js";
import { normalizeSendAdmission } from "../adapters/quota-failure.js";
import { isRecoveryModelReference, quotaEvidenceModelReference } from "../recovery-model-reference.js";
import { isLeafAllowedByOwnerRule } from "../model-launch-policy.js";
import { JudgeRequestTrace, JudgeRequestError } from "./judge-request.js";
import { UserStyleStore, USER_STYLE_PROMPT, type StyleObservation } from "./user-style.js";
import type { RecoveryAdmissionGate, RecoveryOperation } from "./recovery-admission.js";
import {parseNativeOwnerProof,type NativeOwnerProof,type WorkspaceCrash} from '../adapters/zcode-workspace-lifecycle.js';
import { PendingQuestionGate } from "./pending-question-gate.js";
import type { ChoiceRegistry } from "./choice-registry.js";
import type { HumanRequestRegistry } from "../human-request/registry.js";
import type { CodexTrackedTurnCompletion } from "../adapters/codex-app-server.js";
import { createHash, randomUUID } from "node:crypto";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname, join, normalize } from "node:path";
import lockfile from "proper-lockfile";
import type { AgentSession, HarnessAdapter, HarnessEvent, HarnessType, SendMessageResult, SessionMessageView, SessionSnapshotReceipt } from "../types/index.js";
import { localSessionHostId } from "../types/index.js";
import type { HumanStopStore } from "../human-stop-store.js";
import { cacheWindowFor, continuationModelFor, HANDOFF_CONTINUATION_GUIDE, HANDOFF_SUMMARY_GUIDE, handoffUserEvidence, movePinnedContinuation, semanticTranscript, unfinishedProbeDelayMs, type CacheHandoffService } from "../cache-handoff.js";
import { deferredMessages, isBusyCodexWriter, type DeferredMessageStore } from "../deferred-messages.js";
import { effectivePolicyAllowsTarget, type EffectivePolicy } from "./policy.js";
import type { AutopilotPolicyStore } from "./policy-store.js";
import type { AutopilotSessionStore } from "./session-store.js";
import { AutomationLaunchPolicyStore, findGoverningProjectRoute, operatorCohortRecoveryAllowed } from "../automation-launch-policy.js";
import { projectRecoveryModelAllowed, resolveProjectRecoveryModels } from "../automation/project-recovery-models.js";
import { resolveAutopilotStateDir } from "./state-dir.js";
import { automationDisarmDecision, sessionWorkKey, AutomationDisarmStore } from "../automation-disarm/index.js";
export type UnfinishedSessionState = "active" | "recovering" | "exhausted";

type CodexRebootRecoveryMarker = {
  turnId: string;
  userMessageId: string;
  dispatchInputId: string;
  dispatchGenerationId: string;
  phase: "ready" | "dispatching";
  priorAcceptedAt: string;
  priorAcceptedFingerprint?: string;
  priorAdmissionPhase: "in_progress";
  priorLastNativeProgressAt?: string;
  priorGenerationId: string;
};

export type SessionAutostartOverride = {
  harness: HarnessType;
  sessionId: string;
  cwd: string;
  enabled: boolean;
  updatedAt: string;
};

export type SessionAutostartHarnessOverride = {
  harness: HarnessType;
  enabled: boolean;
  updatedAt: string;
};

export type WaitForQuotaSource = "session" | "harness" | "global" | "default";

export type WaitForQuotaHarnessOverride = {
  harness: HarnessType;
  waitForQuota: boolean;
  fallbackForQuota?: boolean;
  updatedAt: string;
};

export type WaitForQuotaSessionOverride = {
  harness: HarnessType;
  sessionId: string;
  cwd: string;
  waitForQuota: boolean;
  fallbackForQuota?: boolean;
  updatedAt: string;
};

export type SessionAutostartFile = {
  version: 8;
  enabled: boolean;
  /** Independent opt-in for exact terminal provider quota recovery. */
  waitForQuota: boolean;
  fallbackForQuota?: boolean;
  /** Keep Codex/ZCode sessions visible while Autocontinue is responsible for them. */
  pinActiveSessions: boolean;
  /** Start a compact replacement after the provider cache window expires. */
  rolloverExpiredCache: boolean;
  /** Pin the replacement, then unpin the stale source sessions after a successful handoff. */
  movePinnedOnRollover: boolean;
  inventoryWindowHours: number;
  evidenceMessageCount: number;
  recoverOnFailure: boolean;
  recoverOnDisconnect: boolean;
  watchdogEnabled: boolean;
  watchdogIntervalSeconds: number;
  stalledTurnMinutes: number;
  judgeModel: string;
  autopilotJudgeModel: string;
  harnesses: SessionAutostartHarnessOverride[];
  sessions: SessionAutostartOverride[];
  waitForQuotaHarnesses: WaitForQuotaHarnessOverride[];
  waitForQuotaSessions: WaitForQuotaSessionOverride[];
};

/** Independent opt-out setting for restart continuation; it does not read autopilot policy. */
export class SessionAutostartStore {
  private operation: Promise<unknown> = Promise.resolve();

  constructor(private readonly path: string, private readonly env: NodeJS.ProcessEnv = process.env) {}

  async getSettings(): Promise<SessionAutostartFile & { source: "persisted" | "default"; waitForQuotaSource: "global" | "default" }> {
    const loaded = await this.readOptional();
    return loaded
      ? { ...cloneAutostartFile(loaded), source: "persisted", waitForQuotaSource: "global" }
      : { ...defaultAutostartFile(this.env), source: "default", waitForQuotaSource: "default" };
  }

  async getEffective(harness: string, sessionId: string, cwd: string): Promise<{
    enabled: boolean;
    source: "session" | "harness" | "global" | "default";
    cwd: string;
    updatedAt?: string;
    waitForQuota: boolean;
  fallbackForQuota?: boolean;
    waitForQuotaSource: WaitForQuotaSource;
    waitForQuotaOverride?: boolean;
  }> {
    const normalizedHarness = harnessType(harness);
    const normalizedCwd = normalize(bounded(cwd, "cwd"));
    const normalizedSessionId = bounded(sessionId, "sessionId");
    const settings = await this.getSettings();
    const aliases = settings.sessions.filter((record) => record.harness === normalizedHarness && record.sessionId === normalizedSessionId);
    const override = resolveSessionOverride(aliases, normalizedCwd);
    const resolvedQuota = resolveWaitForQuota(settings, normalizedHarness, normalizedSessionId, normalizedCwd);
    const quota = { ...resolvedQuota, fallbackForQuota: normalizedHarness === "codex" ? false : resolvedQuota.fallbackForQuota };
    if (override) return { enabled: override.enabled, source: "session", cwd: override.cwd, updatedAt: override.updatedAt, ...quota };
    const harnessOverride = settings.harnesses.find((record) => record.harness === normalizedHarness);
    return harnessOverride
      ? { enabled: harnessOverride.enabled, source: "harness", cwd: normalize(bounded(cwd, "cwd")), updatedAt: harnessOverride.updatedAt, ...quota }
      : { enabled: settings.enabled, source: settings.source === "persisted" ? "global" : "default", cwd: normalizedCwd, ...quota };
  }

  async setGlobalWaitForQuota(waitForQuota: boolean): Promise<SessionAutostartFile> {
    if (typeof waitForQuota !== "boolean") throw new Error("waitForQuota must be a boolean");
    return this.setGlobalOptions({ waitForQuota });
  }

  async setHarnessWaitForQuota(harness: string, waitForQuota: boolean | null, now = new Date(), fallbackForQuota?: boolean | null): Promise<void> {
    const normalizedHarness = harnessType(harness);
    if (normalizedHarness === "codex" && fallbackForQuota === true) throw new Error("Codex supports original-model quota waiting only");
    if (waitForQuota !== null && typeof waitForQuota !== "boolean") throw new Error("waitForQuota must be a boolean or null");
    if (fallbackForQuota != null && typeof fallbackForQuota !== "boolean") throw new Error("fallbackForQuota must be a boolean or null");
    await this.mutate((file) => {
      const index = file.waitForQuotaHarnesses.findIndex((record) => record.harness === normalizedHarness);
      if (waitForQuota === null) {
        if (index >= 0) file.waitForQuotaHarnesses.splice(index, 1);
        return;
      }
      const record = { harness: normalizedHarness, waitForQuota, fallbackForQuota: fallbackForQuota ?? file.waitForQuotaHarnesses[index]?.fallbackForQuota ?? file.fallbackForQuota ?? false, updatedAt: now.toISOString() };
      if (index < 0) file.waitForQuotaHarnesses.push(record);
      else file.waitForQuotaHarnesses[index] = record;
      file.waitForQuotaHarnesses.sort((left, right) => left.harness.localeCompare(right.harness));
    });
  }

  async setSessionWaitForQuota(target: { harness: string; sessionId: string; cwd: string }, waitForQuota: boolean | null, now = new Date(), fallbackForQuota?: boolean | null): Promise<void> {
    const normalized = {
      harness: harnessType(target.harness),
      sessionId: bounded(target.sessionId, "sessionId"),
      cwd: normalize(bounded(target.cwd, "cwd")),
    };
    if (normalized.harness === "codex" && fallbackForQuota === true) throw new Error("Codex supports original-model quota waiting only");
    if (waitForQuota !== null && typeof waitForQuota !== "boolean") throw new Error("waitForQuota must be a boolean or null");
    if (fallbackForQuota != null && typeof fallbackForQuota !== "boolean") throw new Error("fallbackForQuota must be a boolean or null");
    await this.mutate((file) => {
      const key = sessionKey(normalized.harness, normalized.sessionId, normalized.cwd);
      const index = file.waitForQuotaSessions.findIndex((record) => sessionKey(record.harness, record.sessionId, record.cwd) === key);
      if (waitForQuota === null) {
        if (index >= 0) file.waitForQuotaSessions.splice(index, 1);
        return;
      }
      const record = { ...normalized, waitForQuota, fallbackForQuota: fallbackForQuota ?? file.waitForQuotaSessions[index]?.fallbackForQuota ?? file.waitForQuotaHarnesses.find(row => row.harness === normalized.harness)?.fallbackForQuota ?? file.fallbackForQuota ?? false, updatedAt: now.toISOString() };
      if (index < 0) file.waitForQuotaSessions.push(record);
      else file.waitForQuotaSessions[index] = record;
      file.waitForQuotaSessions.sort((left, right) => sessionKey(left.harness, left.sessionId, left.cwd).localeCompare(sessionKey(right.harness, right.sessionId, right.cwd)));
    });
  }

  async setGlobal(enabled: boolean): Promise<SessionAutostartFile> {
    return this.setGlobalOptions({ enabled });
  }

  async setGlobalOptions(input: { enabled?: boolean; waitForQuota?: boolean; fallbackForQuota?: boolean }): Promise<SessionAutostartFile> {
    if (input.enabled === undefined && input.waitForQuota === undefined && input.fallbackForQuota === undefined) throw new Error("at least one global setting is required");
    if (input.enabled !== undefined && typeof input.enabled !== "boolean") throw new Error("enabled must be a boolean");
    if (input.waitForQuota !== undefined && typeof input.waitForQuota !== "boolean") throw new Error("waitForQuota must be a boolean");
    if (input.fallbackForQuota !== undefined && typeof input.fallbackForQuota !== "boolean") throw new Error("fallbackForQuota must be a boolean");
    return this.mutate((file) => {
      if (input.enabled !== undefined) file.enabled = input.enabled;
      if (input.waitForQuota !== undefined) file.waitForQuota = input.waitForQuota;
      if (input.fallbackForQuota !== undefined) file.fallbackForQuota = input.fallbackForQuota;
      return cloneAutostartFile(file);
    });
  }

  async setRuntimeSettings(input: { enabled?: boolean; waitForQuota?: boolean; fallbackForQuota?: boolean; pinActiveSessions?: boolean; inventoryWindowHours: number; evidenceMessageCount: number; judgeModel: string; autopilotJudgeModel: string; rolloverExpiredCache?: boolean; movePinnedOnRollover?: boolean; recoverOnFailure?: boolean; recoverOnDisconnect?: boolean; watchdogEnabled?: boolean; watchdogIntervalSeconds?: number; stalledTurnMinutes?: number }): Promise<SessionAutostartFile> {
    const inventoryWindowHours = positiveInteger(input.inventoryWindowHours, -1);
    if (inventoryWindowHours < 1 || inventoryWindowHours > 24 * 90) throw new Error("inventoryWindowHours must be an integer from 1 to 2160");
    const evidenceMessageCount = positiveInteger(input.evidenceMessageCount, -1);
    if (evidenceMessageCount < 2 || evidenceMessageCount > MAX_EVIDENCE_MESSAGE_COUNT) throw new Error(`evidenceMessageCount must be an integer from 2 to ${MAX_EVIDENCE_MESSAGE_COUNT}`);
    const judgeModel = boundedText(input.judgeModel, "judgeModel", 256).trim();
    const autopilotJudgeModel = boundedText(input.autopilotJudgeModel, "autopilotJudgeModel", 256).trim();
    if (!judgeModel || !autopilotJudgeModel) throw new Error("judge models must not be empty");
    if (input.enabled !== undefined && typeof input.enabled !== "boolean") throw new Error("enabled must be a boolean");
    if (input.waitForQuota !== undefined && typeof input.waitForQuota !== "boolean") throw new Error("waitForQuota must be a boolean");
    if (input.fallbackForQuota !== undefined && typeof input.fallbackForQuota !== "boolean") throw new Error("fallbackForQuota must be a boolean");
    if (input.pinActiveSessions !== undefined && typeof input.pinActiveSessions !== "boolean") throw new Error("pinActiveSessions must be a boolean");
    if (input.rolloverExpiredCache !== undefined && typeof input.rolloverExpiredCache !== "boolean") throw new Error("rolloverExpiredCache must be a boolean");
    if (input.movePinnedOnRollover !== undefined && typeof input.movePinnedOnRollover !== "boolean") throw new Error("movePinnedOnRollover must be a boolean");
    if (input.recoverOnFailure !== undefined && typeof input.recoverOnFailure !== "boolean") throw new Error("recoverOnFailure must be a boolean");
    if (input.recoverOnDisconnect !== undefined && typeof input.recoverOnDisconnect !== "boolean") throw new Error("recoverOnDisconnect must be a boolean");
    if (input.watchdogEnabled !== undefined && typeof input.watchdogEnabled !== "boolean") throw new Error("watchdogEnabled must be a boolean");
    const watchdogIntervalSeconds = boundedInteger(input.watchdogIntervalSeconds ?? 10, 5, 300, "watchdogIntervalSeconds");
    const stalledTurnMinutes = boundedInteger(input.stalledTurnMinutes ?? 2, 1, 120, "stalledTurnMinutes");
    return this.mutate((file) => {
      if (input.enabled !== undefined) file.enabled = input.enabled;
      if (input.waitForQuota !== undefined) file.waitForQuota = input.waitForQuota;
      if (input.fallbackForQuota !== undefined) file.fallbackForQuota = input.fallbackForQuota;
      if (input.pinActiveSessions !== undefined) file.pinActiveSessions = input.pinActiveSessions;
      file.inventoryWindowHours = inventoryWindowHours;
      file.evidenceMessageCount = evidenceMessageCount;
      file.judgeModel = judgeModel;
      file.autopilotJudgeModel = autopilotJudgeModel;
      if (input.rolloverExpiredCache !== undefined) file.rolloverExpiredCache = input.rolloverExpiredCache;
      if (input.movePinnedOnRollover !== undefined) file.movePinnedOnRollover = input.movePinnedOnRollover;
      if (input.recoverOnFailure !== undefined) file.recoverOnFailure = input.recoverOnFailure;
      if (input.recoverOnDisconnect !== undefined) file.recoverOnDisconnect = input.recoverOnDisconnect;
      if (input.watchdogEnabled !== undefined) file.watchdogEnabled = input.watchdogEnabled;
      file.watchdogIntervalSeconds = watchdogIntervalSeconds;
      file.stalledTurnMinutes = stalledTurnMinutes;
      return cloneAutostartFile(file);
    });
  }

  async getHarnessEffective(harness: string): Promise<{
    enabled: boolean;
    source: "harness" | "global" | "default";
    updatedAt?: string;
    waitForQuota: boolean;
  fallbackForQuota?: boolean;
    waitForQuotaSource: Exclude<WaitForQuotaSource, "session">;
    waitForQuotaOverride?: boolean;
  }> {
    const normalizedHarness = harnessType(harness);
    const settings = await this.getSettings();
    const override = settings.harnesses.find((record) => record.harness === normalizedHarness);
    const quotaOverride = settings.waitForQuotaHarnesses.find((record) => record.harness === normalizedHarness);
    const quota = quotaOverride
      ? { waitForQuota: quotaOverride.waitForQuota, fallbackForQuota: normalizedHarness === "codex" ? false : quotaOverride.fallbackForQuota ?? false, waitForQuotaSource: "harness" as const, waitForQuotaOverride: quotaOverride.waitForQuota }
      : { waitForQuota: settings.waitForQuota, fallbackForQuota: normalizedHarness === "codex" ? false : settings.fallbackForQuota ?? false, waitForQuotaSource: settings.waitForQuotaSource };
    return override
      ? { enabled: override.enabled, source: "harness", updatedAt: override.updatedAt, ...quota }
      : { enabled: settings.enabled, source: settings.source === "persisted" ? "global" : "default", ...quota };
  }

  async setHarness(harness: string, enabled: boolean, now = new Date()): Promise<SessionAutostartHarnessOverride> {
    const normalized: SessionAutostartHarnessOverride = {
      harness: harnessType(harness),
      enabled,
      updatedAt: now.toISOString(),
    };
    return this.mutate((file) => {
      const index = file.harnesses.findIndex((record) => record.harness === normalized.harness);
      if (index < 0) file.harnesses.push(normalized);
      else file.harnesses[index] = normalized;
      file.harnesses.sort((left, right) => left.harness.localeCompare(right.harness));
      return { ...normalized };
    });
  }

  async deleteHarness(harness: string): Promise<boolean> {
    return this.mutate((file) => {
      const normalizedHarness = harnessType(harness);
      const before = file.harnesses.length + file.waitForQuotaHarnesses.length;
      file.harnesses = file.harnesses.filter((record) => record.harness !== normalizedHarness);
      file.waitForQuotaHarnesses = file.waitForQuotaHarnesses.filter((record) => record.harness !== normalizedHarness);
      return file.harnesses.length + file.waitForQuotaHarnesses.length !== before;
    });
  }

  async setSession(target: { harness: string; sessionId: string; cwd: string }, enabled: boolean, now = new Date()): Promise<SessionAutostartOverride> {
    const normalized: SessionAutostartOverride = {
      harness: harnessType(target.harness),
      sessionId: bounded(target.sessionId, "sessionId"),
      cwd: normalize(bounded(target.cwd, "cwd")),
      enabled,
      updatedAt: now.toISOString(),
    };
    return this.mutate((file) => {
      const key = sessionKey(normalized.harness, normalized.sessionId, normalized.cwd);
      const index = file.sessions.findIndex((record) => sessionKey(record.harness, record.sessionId, record.cwd) === key);
      if (index < 0) file.sessions.push(normalized);
      else file.sessions[index] = normalized;
      file.sessions.sort((left, right) => sessionKey(left.harness, left.sessionId, left.cwd).localeCompare(sessionKey(right.harness, right.sessionId, right.cwd)));
      return { ...normalized };
    });
  }

  async deleteSession(harness: string, sessionId: string): Promise<boolean> {
    return this.mutate((file) => {
      const normalizedHarness = harnessType(harness);
      const normalizedSessionId = bounded(sessionId, "sessionId");
      const before = file.sessions.length + file.waitForQuotaSessions.length;
      file.sessions = file.sessions.filter((record) => record.harness !== normalizedHarness || record.sessionId !== normalizedSessionId);
      file.waitForQuotaSessions = file.waitForQuotaSessions.filter((record) => record.harness !== normalizedHarness || record.sessionId !== normalizedSessionId);
      return file.sessions.length + file.waitForQuotaSessions.length !== before;
    });
  }

  /** Atomically rewrite every legacy session override to the canonical cwd. */
  async migrateWorkspaceIdentities(sessions: AgentSession[]): Promise<number> {
    if (sessions.length === 0) return 0;
    return this.mutate((file) => {
      let migrated = 0;
      for (const session of sessions) {
        const harness = harnessType(session.harness);
        const matches = file.sessions.filter((record) => record.harness === harness && record.sessionId === session.id);
        if (matches.length === 0) continue;
        const canonicalCwd = normalize(session.cwd);
        if (matches.length === 1 && matches[0]!.cwd === canonicalCwd) continue;
        const selected = resolveSessionOverride(matches, canonicalCwd)!;
        file.sessions = file.sessions.filter((record) => record.harness !== harness || record.sessionId !== session.id);
        file.sessions.push({ ...selected, cwd: canonicalCwd });
        migrated += matches.length;
      }
      file.sessions.sort((left, right) => sessionKey(left.harness, left.sessionId, left.cwd).localeCompare(sessionKey(right.harness, right.sessionId, right.cwd)));
      return migrated;
    }, (migrated) => migrated > 0);
  }

  private async readOptional(): Promise<SessionAutostartFile | null> {
    try {
      return parseAutostartFile(JSON.parse(await readFile(this.path, "utf8")) as unknown, this.env);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
      throw error;
    }
  }

  private async mutate<T>(
    operation: (file: SessionAutostartFile) => T | Promise<T>,
    shouldWrite: (result: T) => boolean = () => true,
  ): Promise<T> {
    const previous = this.operation;
    let release!: () => void;
    this.operation = new Promise<void>((resolve) => { release = resolve; });
    await previous;
    try {
      const file = await this.readOptional() ?? defaultAutostartFile(this.env);
      const result = await operation(file);
      if (shouldWrite(result)) await atomicWrite(this.path, file);
      return result;
    } finally {
      release();
    }
  }
}


function parseAutostartFile(value: unknown, env: NodeJS.ProcessEnv = process.env): SessionAutostartFile {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("session autostart settings must be an object");
  const object = value as Record<string, unknown>;
  if ((object.version !== 1 && object.version !== 2 && object.version !== 3 && object.version !== 4 && object.version !== 5 && object.version !== 6 && object.version !== 7 && object.version !== 8) || typeof object.enabled !== "boolean" || !Array.isArray(object.sessions)) throw new Error("invalid session autostart settings");
  const harnesses = object.version >= 2 ? object.harnesses : [];
  if (!Array.isArray(harnesses)) throw new Error("invalid session autostart harness overrides");
  const waitForQuotaHarnesses = object.version === 8 ? (object.waitForQuotaHarnesses ?? []) : [];
  const waitForQuotaSessions = object.version === 8 ? (object.waitForQuotaSessions ?? []) : [];
  if (!Array.isArray(waitForQuotaHarnesses) || !Array.isArray(waitForQuotaSessions)) throw new Error("invalid waitForQuota overrides");
  const defaults = defaultAutostartFile(env);
  return {
    version: 8,
    enabled: object.enabled,
    fallbackForQuota: object.fallbackForQuota === undefined ? false : booleanSetting(object.fallbackForQuota, "fallbackForQuota"),
    waitForQuota: object.version === 8 && object.waitForQuota !== undefined ? booleanSetting(object.waitForQuota, "waitForQuota") : false,
    pinActiveSessions: object.version === 8 && object.pinActiveSessions !== undefined ? booleanSetting(object.pinActiveSessions, "pinActiveSessions") : defaults.pinActiveSessions,
    rolloverExpiredCache: object.version >= 4 ? booleanSetting(object.rolloverExpiredCache, "rolloverExpiredCache") : defaults.rolloverExpiredCache,
    movePinnedOnRollover: object.version >= 5 ? booleanSetting(object.movePinnedOnRollover, "movePinnedOnRollover") : defaults.movePinnedOnRollover,
    inventoryWindowHours: object.version >= 3 ? runtimeHours(object.inventoryWindowHours) : defaults.inventoryWindowHours,
    evidenceMessageCount: object.version >= 6 && object.evidenceMessageCount !== undefined ? evidenceCount(object.evidenceMessageCount) : defaults.evidenceMessageCount,
    recoverOnFailure: object.recoverOnFailure === undefined ? defaults.recoverOnFailure : booleanSetting(object.recoverOnFailure, "recoverOnFailure"),
    recoverOnDisconnect: object.recoverOnDisconnect === undefined ? defaults.recoverOnDisconnect : booleanSetting(object.recoverOnDisconnect, "recoverOnDisconnect"),
    watchdogEnabled: object.version >= 6 && object.watchdogEnabled !== undefined ? booleanSetting(object.watchdogEnabled, "watchdogEnabled") : defaults.watchdogEnabled,
    watchdogIntervalSeconds: object.version >= 6 && object.watchdogIntervalSeconds !== undefined ? boundedInteger(object.watchdogIntervalSeconds, 5, 300, "watchdogIntervalSeconds") : defaults.watchdogIntervalSeconds,
    stalledTurnMinutes: object.version >= 6 && object.stalledTurnMinutes !== undefined ? boundedInteger(object.stalledTurnMinutes, 1, 120, "stalledTurnMinutes") : defaults.stalledTurnMinutes,
    judgeModel: object.version >= 3 ? runtimeModel(object.judgeModel, "judgeModel") : defaults.judgeModel,
    autopilotJudgeModel: object.version >= 3 ? runtimeModel(object.autopilotJudgeModel, "autopilotJudgeModel") : defaults.autopilotJudgeModel,
    harnesses: harnesses.map((value) => {
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid session autostart harness override");
      const record = value as Record<string, unknown>;
      if (typeof record.enabled !== "boolean") throw new Error("invalid session autostart harness override enabled flag");
      return {
        harness: harnessType(record.harness),
        enabled: record.enabled,
        updatedAt: isoDate(record.updatedAt, "updatedAt"),
      };
    }),
    sessions: object.sessions.map((value) => {
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid session autostart override");
      const record = value as Record<string, unknown>;
      if (typeof record.enabled !== "boolean") throw new Error("invalid session autostart override enabled flag");
      return {
        harness: harnessType(record.harness),
        sessionId: bounded(record.sessionId, "sessionId"),
        cwd: normalize(bounded(record.cwd, "cwd")),
        enabled: record.enabled,
        updatedAt: isoDate(record.updatedAt, "updatedAt"),
      };
    }),
    waitForQuotaHarnesses: waitForQuotaHarnesses.map((value) => {
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid waitForQuota harness override");
      const record = value as Record<string, unknown>;
      return { harness: harnessType(record.harness), waitForQuota: booleanSetting(record.waitForQuota, "waitForQuota"), fallbackForQuota: record.fallbackForQuota === undefined ? false : booleanSetting(record.fallbackForQuota, "fallbackForQuota"), updatedAt: isoDate(record.updatedAt, "updatedAt") };
    }),
    waitForQuotaSessions: waitForQuotaSessions.map((value) => {
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("invalid waitForQuota session override");
      const record = value as Record<string, unknown>;
      return { harness: harnessType(record.harness), sessionId: bounded(record.sessionId, "sessionId"), cwd: normalize(bounded(record.cwd, "cwd")),
        waitForQuota: booleanSetting(record.waitForQuota, "waitForQuota"), fallbackForQuota: record.fallbackForQuota === undefined ? false : booleanSetting(record.fallbackForQuota, "fallbackForQuota"), updatedAt: isoDate(record.updatedAt, "updatedAt") };
    }),
  };
}

function defaultAutostartFile(env: NodeJS.ProcessEnv): SessionAutostartFile {
  return {
    version: 8,
    enabled: env.AGENT_HERDER_UNFINISHED_AUTOSTART !== "false",
    waitForQuota: false,
    fallbackForQuota: false,
    pinActiveSessions: env.AGENT_HERDER_UNFINISHED_PIN_ACTIVE_SESSIONS !== "false",
    rolloverExpiredCache: false,
    movePinnedOnRollover: false,
    inventoryWindowHours: positiveInteger(Number(env.AGENT_HERDER_UNFINISHED_INVENTORY_HOURS || 48), 48),
    evidenceMessageCount: evidenceCount(Number(env.AGENT_HERDER_UNFINISHED_EVIDENCE_MESSAGES || DEFAULT_EVIDENCE_MESSAGE_COUNT)),
    recoverOnFailure: env.AGENT_HERDER_UNFINISHED_RECOVER_ON_FAILURE !== "false",
    recoverOnDisconnect: env.AGENT_HERDER_UNFINISHED_RECOVER_ON_DISCONNECT !== "false",
    watchdogEnabled: env.AGENT_HERDER_UNFINISHED_WATCHDOG === "true",
    watchdogIntervalSeconds: boundedInteger(Number(env.AGENT_HERDER_UNFINISHED_WATCHDOG_INTERVAL_SECONDS || 10), 5, 300, "watchdogIntervalSeconds"),
    stalledTurnMinutes: boundedInteger(Number(env.AGENT_HERDER_UNFINISHED_STALLED_TURN_MINUTES || 2), 1, 120, "stalledTurnMinutes"),
    judgeModel: env.AGENT_HERDER_UNFINISHED_JUDGE_MODEL?.trim() || "MiniMax-M3.1-Flash",
    autopilotJudgeModel: env.AGENT_HERDER_AUTOPILOT_JUDGE_MODEL?.trim() || "MiniMax-M3",
    harnesses: [],
    sessions: [],
    waitForQuotaHarnesses: [],
    waitForQuotaSessions: [],
  };
}

function booleanSetting(value: unknown, field: string): boolean {
  if (typeof value !== "boolean") throw new Error(`invalid ${field}`);
  return value;
}

function runtimeHours(value: unknown): number {
  const hours = positiveInteger(value, -1);
  if (hours < 1 || hours > 24 * 90) throw new Error("invalid inventoryWindowHours");
  return hours;
}

function runtimeModel(value: unknown, field: string): string {
  const model = boundedText(value, field, 256).trim();
  if (!model) throw new Error(`invalid ${field}`);
  return model;
}

function evidenceCount(value: unknown): number {
  const count = positiveInteger(value, -1);
  if (count < 2 || count > MAX_EVIDENCE_MESSAGE_COUNT) throw new Error("invalid evidenceMessageCount");
  return count;
}

function cloneAutostartFile(file: SessionAutostartFile): SessionAutostartFile {
  return {
    ...file,
    harnesses: file.harnesses.map((record) => ({ ...record })),
    sessions: file.sessions.map((record) => ({ ...record })),
    waitForQuotaHarnesses: file.waitForQuotaHarnesses.map((record) => ({ ...record })),
    waitForQuotaSessions: file.waitForQuotaSessions.map((record) => ({ ...record })),
  };
}

function resolveWaitForQuota(
  settings: SessionAutostartFile & { source?: "persisted" | "default" },
  harness: HarnessType,
  sessionId: string,
  cwd: string,
): { waitForQuota: boolean; fallbackForQuota: boolean; waitForQuotaSource: WaitForQuotaSource; waitForQuotaOverride?: boolean } {
  const session = settings.waitForQuotaSessions.find((record) => sessionKey(record.harness, record.sessionId, record.cwd) === sessionKey(harness, sessionId, cwd));
  if (session) return { waitForQuota: session.waitForQuota, fallbackForQuota: session.fallbackForQuota ?? false, waitForQuotaSource: "session", waitForQuotaOverride: session.waitForQuota };
  const byHarness = settings.waitForQuotaHarnesses.find((record) => record.harness === harness);
  if (byHarness) return { waitForQuota: byHarness.waitForQuota, fallbackForQuota: byHarness.fallbackForQuota ?? false, waitForQuotaSource: "harness", waitForQuotaOverride: byHarness.waitForQuota };
  return { waitForQuota: settings.waitForQuota, fallbackForQuota: settings.fallbackForQuota ?? false, waitForQuotaSource: settings.source === "persisted" ? "global" : "default" };
}

function harnessType(value: unknown): HarnessType {
  if (typeof value !== "string" || !isSupportedHarness(value)) throw new Error("unsupported unfinished-session harness");
  return value;
}

function sessionKey(harness: HarnessType, sessionId: string, workspaceIdentity?: string): string {
  const base = `${harness}:${bounded(sessionId, "sessionId")}`;
  return workspaceIdentity ? `${base}:${normalize(bounded(workspaceIdentity, "workspaceIdentity"))}` : base;
}

function resolveSessionOverride(
  records: SessionAutostartOverride[],
  canonicalCwd: string,
): SessionAutostartOverride | undefined {
  if (records.length === 0) return undefined;
  const newestTimestamp = Math.max(...records.map((record) => Date.parse(record.updatedAt)));
  const newest = records.filter((record) => Date.parse(record.updatedAt) === newestTimestamp);
  // Recency is authoritative. At an exact timestamp tie, opt-out is the safe
  // fallback; otherwise prefer the canonical row over a stale cwd alias.
  return newest.find((record) => !record.enabled)
    ?? newest.find((record) => normalize(record.cwd) === normalize(canonicalCwd))
    ?? newest[0];
}


function bounded(value: unknown, label: string): string {
  if (typeof value !== "string" || !value.trim() || value.length > MAX_TEXT) throw new Error(`${label} must be bounded non-empty text`);
  return value.trim();
}

function boundedText(value: unknown, label: string, max: number, allowEmpty = false): string {
  if (typeof value !== "string" || (!allowEmpty && !value.trim()) || value.length > max) {
    throw new Error(`${label} must be bounded text`);
  }
  return value.trim();
}

function positiveInteger(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isInteger(value) && value > 0 ? value : fallback;
}

function boundedInteger(value: unknown, min: number, max: number, field: string): number {
  const parsed = positiveInteger(value, -1);
  if (parsed < min || parsed > max) throw new Error(`${field} must be an integer from ${min} to ${max}`);
  return parsed;
}

async function atomicWrite(path: string, value: unknown): Promise<void> {
  await mkdir(dirname(path), { recursive: true });
  const temporary = `${path}.${process.pid}.${randomUUID()}.tmp`;
  await writeFile(temporary, `${JSON.stringify(value, null, 2)}\n`, { encoding: "utf8", mode: 0o600 });
  await rename(temporary, path);
}

const MAX_TEXT = 1_024;
const DEFAULT_EVIDENCE_MESSAGE_COUNT = 200;
const MAX_EVIDENCE_MESSAGE_COUNT = 200;
function isSupportedHarness(value: string): value is HarnessType {
  return (SUPPORTED_HARNESSES as readonly string[]).includes(value);
}

function isoDate(value: unknown, label: string): string {
  if (typeof value !== "string" || Number.isNaN(Date.parse(value))) throw new Error(`${label} must be an ISO timestamp`);
  return new Date(value).toISOString();
}
const SUPPORTED_HARNESSES: readonly HarnessType[] = ["codex", "opencode", "claude", "qoder", "hermes", "zcode", "fast-agent", "chatgpt", "zai"];
