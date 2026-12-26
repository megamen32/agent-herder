import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname, normalize } from "node:path";
import { createHash } from "node:crypto";
import lockfile from "proper-lockfile";
import { GoalStore, type GoalIdentity } from "./goal-store.js";
import { AUTOPILOT_HARNESSES } from "./policy.js";
import { isHealthPlanId, parseNoticeIncident, type HealthPlanId, type NoticeIncidentBinding } from "./notice-incident.js";

import type { AutopilotHarness } from "../web-ui/harness-automation-settings.js"; export type { AutopilotHarness } from "../web-ui/harness-automation-settings.js";
export function isAutopilotHarness(value: unknown): value is AutopilotHarness {
  return AUTOPILOT_HARNESSES.some(harness => harness === value);
}
export type NoticeAttempt = { incidentId: string; attemptId: string };
export function parseNoticeAttempt(value: unknown): NoticeAttempt {
  const input = value as Record<string, unknown> | null;
  if (!input || Array.isArray(input) || ['incidentId', 'attemptId'].some(key =>
    typeof input[key] !== 'string' || !(input[key] as string).trim() || (input[key] as string).length > 128 || /[\r\n\0]/.test(input[key] as string))) {
    throw new Error('noticeAttempt requires bounded incidentId and attemptId');
  }
  return { incidentId: (input.incidentId as string).trim(), attemptId: (input.attemptId as string).trim() };
}

export type AutopilotSessionOverride = {
  harness: AutopilotHarness;
  sessionId: string;
  cwd: string;
  /** Absent after reset: inherit policy while retaining original incident identity. */
  enabled?: boolean;
  executor?: "rust" | "typescript";
  updatedAt: string;
  noticeIncident?: NoticeIncidentBinding;
  /** Current delivery, distinct from the immutable first incident of a coalesced session. */
  noticeAttempt?: NoticeAttempt;
};

/**
 * The durable file of the session switches.
 *
 * The launch plans are the selected health plans the center stated for a
 * launch. They live next to the sessions because the plan of a launch must
 * survive the restart that happens between the launch call and the arming
 * call of the same session: the arming call carries the incident id only, so
 * a plan kept in the process memory alone would be lost with the process.
 */
type SessionFile = { version: 1; sessions: AutopilotSessionOverride[]; foreignSessions?: unknown[]; launchPlans?: Record<string, HealthPlanId> };

const MAX_TEXT = 512;

export async function readGoalSnapshot(store: GoalStore, identity: GoalIdentity) {
  try { return await store.snapshot(identity); }
  catch (error) {
    if (error instanceof Error && error.message === "goal is not armed for this session") return undefined;
    throw error;
  }
}

/** Durable per-harness session switches shared by slash commands and lifecycle adapters. */
export class AutopilotSessionStore {
  private operation: Promise<unknown> = Promise.resolve();
  private readonly lockTarget: string;

  constructor(private readonly path: string) {
    this.lockTarget = `${path}.lock`;
  }

  get stateDir(): string { return dirname(this.path); }

  /** Serialize a native rule change with its personal switch across CLI and HTTP processes. */
  async withNativeCommand<T>(sessionId: string, command: () => Promise<T>): Promise<T> {
    await mkdir(this.stateDir, { recursive: true });
    const key = createHash("sha256").update(sessionId).digest("hex");
    const release = await lockfile.lock(this.path + ".codex-" + key, {
      realpath: false, retries: { retries: 60, minTimeout: 25, maxTimeout: 200 },
    });
    try { return await command(); } finally { await release(); }
  }

  /** Every remembered session override, including enabled, disabled and
   * inherited-binding rows. Used by the overview endpoint so the chat list
   * can mark sessions whose explicit override is on.
   */
  async list(): Promise<AutopilotSessionOverride[]> {
    const file = await this.read();
    return file.sessions.map((item) => ({ ...item }));
  }

  async get(harness: AutopilotHarness, sessionId: string): Promise<AutopilotSessionOverride | null> {
    const key = sessionKey(harness, sessionId);
    const record = (await this.read()).sessions.find((item) => sessionKey(item.harness, item.sessionId) === key);
    return record ? { ...record } : null;
  }

  async set(
    target: { harness: AutopilotHarness; sessionId: string; cwd: string; executor?: AutopilotSessionOverride["executor"]; noticeIncident?: NoticeIncidentBinding; noticeAttempt?: NoticeAttempt },
    enabled: boolean,
  ): Promise<AutopilotSessionOverride> {
    const normalized = normalizeTarget(target);
    // Fence in-flight goal audits before the legacy switch is persisted. A
    // crash between these writes leaves the stricter stopped state in force.
    if (!enabled) await this.stopGoalIfPresent(normalized);
    return this.mutate(async (file) => {
      const key = sessionKey(normalized.harness, normalized.sessionId);
      const previous = file.sessions.find((item) => sessionKey(item.harness, item.sessionId) === key);
      const previousBinding = previous?.noticeIncident;
      const requested = target.noticeIncident === undefined ? undefined : parseNoticeIncident(target.noticeIncident);
      // The binding of one incident is written once: its incident and project
      // never change, and the working directory of an armed session is the
      // directory of that binding.
      if (previousBinding) {
        if (previous?.cwd !== normalized.cwd) throw new Error("original Notice incident binding cannot be replaced");
        if (requested && (requested.incidentId !== previousBinding.incidentId || requested.project !== previousBinding.project)) {
          throw new Error("original Notice incident binding cannot be replaced");
        }
      }
      // The selected plan of a binding can still be unknown when the binding
      // is written: the center states the plan in the launch message, while
      // the arming call carries the incident id only. A binding without a
      // plan may receive one later; a bound plan is never replaced, because
      // the center accepts the progress of one selected plan only.
      if (previousBinding?.planId && requested?.planId && requested.planId !== previousBinding.planId) {
        throw new Error("original Notice incident health plan cannot be replaced");
      }
      const noticeIncident = requested === undefined
        ? previousBinding
        : {
          ...requested,
          ...(requested.planId || !previousBinding?.planId ? {} : { planId: previousBinding.planId }),
        };
      const executor = target.executor ?? previous?.executor;
      const next: AutopilotSessionOverride = {
        ...normalized,
        enabled,
        ...(executor && { executor }),
        ...(noticeIncident ? { noticeIncident } : {}),
        ...((target.noticeAttempt ?? previous?.noticeAttempt) ? { noticeAttempt: parseNoticeAttempt(target.noticeAttempt ?? previous?.noticeAttempt) } : {}),
        updatedAt: new Date().toISOString(),
      };
      const index = file.sessions.findIndex((item) => sessionKey(item.harness, item.sessionId) === key);
      if (index < 0) file.sessions.push(next);
      else file.sessions[index] = next;
      file.sessions.sort((left, right) => sessionKey(left.harness, left.sessionId).localeCompare(sessionKey(right.harness, right.sessionId)));
      // The plan of the launch is bound to the incident now: the remembered
      // launch plan is not needed any more.
      if (noticeIncident?.planId && file.launchPlans) {
        const plans = { ...file.launchPlans };
        delete plans[key];
        file.launchPlans = plans;
      }
      return { ...next };
    });
  }

  /** Pause one completed attempt atomically; a late receipt cannot pause its successor or create HumanStop. */
  async finishNoticeAttempt(harness: AutopilotHarness, sessionId: string, attempt: NoticeAttempt): Promise<boolean> {
    return this.mutate(async file => {
      const record = file.sessions.find(item => item.harness === harness && item.sessionId === sessionId);
      if (!record || record.noticeAttempt?.incidentId !== attempt.incidentId || record.noticeAttempt?.attemptId !== attempt.attemptId) return false;
      record.enabled = false;
      record.updatedAt = new Date().toISOString();
      return true;
    });
  }

  /**
   * The selected health plan the center stated for the launch of one session.
   *
   * The plan is remembered durably: the arming call of the same session
   * carries the incident id only, so the plan of the launch has to outlive the
   * process that stated it.
   */
  async getLaunchPlan(harness: AutopilotHarness, sessionId: string): Promise<HealthPlanId | undefined> {
    const key = sessionKey(harness, sessionId);
    return (await this.read()).launchPlans?.[key];
  }

  /** Every remembered launch plan, keyed by the session identity. */
  async getLaunchPlans(): Promise<Record<string, HealthPlanId>> {
    return { ...(await this.read()).launchPlans ?? {} };
  }

  /** Remember the selected health plan of one launch, durably. */
  async setLaunchPlan(harness: AutopilotHarness, sessionId: string, planId: HealthPlanId): Promise<HealthPlanId> {
    if (!isHealthPlanId(planId)) throw new Error("launch plan must be a selected health plan");
    const key = sessionKey(harness, sessionId);
    if ((await this.read()).launchPlans?.[key] === planId) return planId;
    return this.mutate(async (file) => {
      file.launchPlans = { ...(file.launchPlans ?? {}), [key]: planId };
      return planId;
    });
  }

  /** Remove an explicit session override so it inherits the harness policy again. */
  async delete(harness: AutopilotHarness, sessionId: string): Promise<boolean> {
    const previous = await this.get(harness, sessionId);
    if (previous) await this.stopGoalIfPresent(previous);
    const key = sessionKey(harness, sessionId);
    return this.mutate(async (file) => {
      const index = file.sessions.findIndex((item) => sessionKey(item.harness, item.sessionId) === key);
      if (index < 0) return false;
      const record = file.sessions[index]!;
      if (record.noticeIncident) {
        if (record.enabled === undefined) return false;
        const { enabled: _override, ...binding } = record;
        file.sessions[index] = { ...binding, updatedAt: new Date().toISOString() };
      } else file.sessions.splice(index, 1);
      return true;
    });
  }

  private async read(): Promise<SessionFile> {
    try {
      const parsed = JSON.parse(await readFile(this.path, "utf8")) as unknown;
      return parseFile(parsed);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return { version: 1, sessions: [] };
      throw error;
    }
  }

  async resumeGoalIfPresent(target: GoalIdentity): Promise<void> {
    const goals = new GoalStore(this.stateDir);
    if (await readGoalSnapshot(goals, target)) await goals.resume(target);
  }

  private async stopGoalIfPresent(target: { harness: AutopilotHarness; sessionId: string; cwd: string }): Promise<void> {
    const goals = new GoalStore(dirname(this.path));
    try {
      const goal = await goals.snapshot(target);
      if (goal.armed || !goal.stopped) await goals.stop(target);
    } catch (error) {
      if (!(error instanceof Error) || error.message !== "goal is not armed for this session") throw error;
    }
  }

  private async mutate<T>(update: (file: SessionFile) => Promise<T> | T): Promise<T> {
    const previous = this.operation;
    let releaseSerial!: () => void;
    this.operation = new Promise<void>((resolve) => { releaseSerial = resolve; });
    await previous;
    try {
      await mkdir(dirname(this.path), { recursive: true });
      await writeFile(this.lockTarget, "", { flag: "a", mode: 0o600 });
      const release = await lockfile.lock(this.lockTarget, {
        realpath: false,
        stale: 30_000,
        update: 10_000,
        retries: { retries: 40, minTimeout: 25, maxTimeout: 100, factor: 1 },
      });
      try {
        const file = await this.read();
        const result = await update(file);
        const temporary = `${this.path}.${process.pid}.tmp`;
        const { foreignSessions = [], ...document } = file;
        await writeFile(temporary, `${JSON.stringify({ ...document, sessions: [...file.sessions, ...foreignSessions] }, null, 2)}\n`, { encoding: "utf8", mode: 0o600 });
        await rename(temporary, this.path);
        return result;
      } finally {
        await release();
      }
    } finally {
      releaseSerial();
    }
  }
}

function parseFile(value: unknown): SessionFile {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("autopilot session state must be an object");
  const object = value as Record<string, unknown>;
  if (object.version !== 1 || !Array.isArray(object.sessions)) throw new Error("invalid autopilot session state");
  const launchPlans = parseLaunchPlans(object.launchPlans);
  // Another version of the plugin can share this file and support additional harnesses.
  const foreign = (item: unknown): boolean => !!item && typeof item === "object" && "harness" in item
    && typeof item.harness === "string" && !!item.harness.trim() && !isAutopilotHarness(item.harness);
  return {
    version: 1,
    foreignSessions: object.sessions.filter(foreign),
    sessions: object.sessions.filter(item => !foreign(item)).map((item) => {
      if (!item || typeof item !== "object" || Array.isArray(item)) throw new Error("invalid autopilot session entry");
      const record = item as Record<string, unknown>;
      if ((record.enabled !== undefined && typeof record.enabled !== "boolean")
        || (record.enabled === undefined && record.noticeIncident === undefined)
        || typeof record.updatedAt !== "string" || Number.isNaN(Date.parse(record.updatedAt))) {
        throw new Error("invalid autopilot session entry metadata");
      }
      return {
        ...normalizeTarget({ harness: record.harness as AutopilotHarness, sessionId: record.sessionId as string, cwd: record.cwd as string }),
        ...(record.enabled === undefined ? {} : { enabled: record.enabled }),
        ...(record.executor === "rust" || record.executor === "typescript" ? { executor: record.executor } : {}),
        // The Rust rule fences its baseline with the exact persisted timestamp.
        updatedAt: record.executor === "rust" ? record.updatedAt : new Date(record.updatedAt).toISOString(),
        ...(record.noticeIncident === undefined ? {} : { noticeIncident: parseNoticeIncident(record.noticeIncident) }),
        ...(record.noticeAttempt === undefined ? {} : { noticeAttempt: parseNoticeAttempt(record.noticeAttempt) }),
      };
    }),
    ...(launchPlans ? { launchPlans } : {}),
  };
}

/**
 * The remembered launch plans of the durable file.
 *
 * An unknown plan id is ignored instead of refused. The launch plan is a
 * pending hint that fills in the missing plan of an arming call, so one
 * unusable entry must not make the whole file unreadable: the armed records
 * of the live state would be lost with it. The plan of a binding stays
 * strict, because there the plan is the published one.
 */
function parseLaunchPlans(value: unknown): Record<string, HealthPlanId> | undefined {
  if (value === undefined) return undefined;
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    console.error("autopilot launch plans are not a map: the remembered launch plans are ignored");
    return undefined;
  }
  const plans: Record<string, HealthPlanId> = {};
  for (const [key, plan] of Object.entries(value as Record<string, unknown>)) {
    if (!isHealthPlanId(plan)) {
      reportUnknownLaunchPlan(key);
      continue;
    }
    plans[key] = plan;
  }
  return plans;
}

/** One reason per unusable entry: the file is read on every operation. */
const reportedLaunchPlans = new Set<string>();

function reportUnknownLaunchPlan(key: string): void {
  if (reportedLaunchPlans.has(key)) return;
  reportedLaunchPlans.add(key);
  console.error(`autopilot launch plan of ${key} is not a selected health plan: the entry is ignored`);
}

function normalizeTarget(target: { harness: AutopilotHarness; sessionId: string; cwd: string }) {
  if (!isAutopilotHarness(target.harness)) throw new Error("unsupported autopilot harness");
  const sessionId = boundedText(target.sessionId, "sessionId");
  const cwd = boundedText(target.cwd, "cwd");
  return { harness: target.harness, sessionId, cwd: normalize(cwd) };
}

function sessionKey(harness: AutopilotHarness, sessionId: string): string {
  return `${harness}:${boundedText(sessionId, "sessionId")}`;
}

function boundedText(value: string, label: string): string {
  if (typeof value !== "string" || !value.trim() || value.length > MAX_TEXT) throw new Error(`${label} must be bounded non-empty text`);
  return value.trim();
}
