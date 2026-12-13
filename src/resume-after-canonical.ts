import { createHash } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
import { type CanonicalAutomationClient, CanonicalHerderError, requireCanonicalMigrationReady } from "./canonical-herder.js";
import { readRetainedResumeAfter } from "./canonical-migration.js";
type ObjectValue = Record<string, unknown>;
const key = (ref: SessionRef) => JSON.stringify([ref.harness, ref.sessionId, ...(ref.hostId ? [ref.hostId] : [])]);
const cloudWaitRef = (ref: SessionRef): string | undefined =>
  ref.harness === "claude" && ref.hostId === "claude-web" ? `claude-web:${ref.sessionId}` : undefined;
const object = (value: unknown): ObjectValue => {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("canonical_wait_projection_invalid");
  return value as ObjectValue;
};
const exact = (value: unknown): value is string => typeof value === "string" && value.length > 0
  && value.length <= 512 && value.trim() === value && !/[\x00-\x1f\x7f]/.test(value);
const publicId = (value: string): boolean => /^wait-rule:[a-f0-9]{64}$/.test(value);
const legacyId = (value: string): boolean => /^wait_[a-f0-9]{32}$/.test(value);
const facadeKey = (value: unknown): value is string => typeof value === "string" && /^resume-after:wait_[a-f0-9]{32}$/.test(value);
const phaseState: Record<string, WaitRecord["state"]> = {
  armed: "waiting", paused: "delivery_blocked", cancelled: "cancelled", dispatching: "dispatching",
  waiting_receipt: "delivery_unknown", delivery_unknown: "delivery_unknown", confirmed: "resumed", rejected: "delivery_blocked",
  failed: "delivery_failed",
};
function fingerprint(wait: Pick<WaitRecord, "owner" | "dependencies" | "message" | "trigger" | "humanRequestId" | "expiresAt">): string {
  return JSON.stringify({ owner: wait.owner, dependencies: wait.dependencies, message: wait.message,
    ...(wait.trigger ? { trigger: wait.trigger } : {}), ...(wait.humanRequestId ? { humanRequestId: wait.humanRequestId } : {}),
    ...(wait.expiresAt ? { expiresAt: wait.expiresAt } : {}),
  });
}
export function canonicalResumeRequest(input: WaitRequest): {
  legacyId: string; requestKey: string; owner: SessionRef; dependencies: SessionRef[]; message: string; fingerprint: string;
} {
  const valid = (ref: SessionRef): boolean => Boolean(ref && exact(ref.harness) && exact(ref.sessionId) && (ref.hostId === undefined || exact(ref.hostId)));
  if (!valid(input.owner)) throw new Error("An exact owner session is required");
  const requested = input.dependencies ?? [];
  if (!Array.isArray(requested) || requested.length > 32 || !requested.every(valid)) throw new Error("Dependencies must contain at most 32 exact sessions");
  if (input.trigger && requested.length) throw new Error("A scheduled resume cannot also wait for session dependencies");
  if (!input.trigger && !requested.length) throw new Error("Provide a schedule trigger or 1..32 session dependencies");
  const dependencies = [...new Map(requested.map(ref => [key(ref), { ...ref }])).values()].sort((a, b) => key(a).localeCompare(key(b)));
  if (dependencies.some(ref => key(ref) === key(input.owner))) throw new Error("A session cannot wait for itself");
  const message = input.message ?? DEFAULT_WAIT_MESSAGE;
  if (typeof message !== "string" || !message.trim() || message.length > 16000) throw new Error("A nonempty continuation up to 16000 characters is required");
  if (input.requestId !== undefined && (typeof input.requestId !== "string" || !input.requestId.trim() || input.requestId.length > 256)) throw new Error("A stable requestId up to 256 characters is required");
  if (input.trigger) {
    if (!input.message?.trim()) throw new Error("A scheduled resume requires an explicit message");
    if (input.trigger.kind === "delay") {
      if (!Number.isSafeInteger(input.trigger.delayMs) || input.trigger.delayMs <= 0) throw new Error("delayMs must be a positive safe integer");
    } else if (input.trigger.kind !== "at" || !validRfc3339Instant(input.trigger.at)) throw new Error("at must be a timezone-qualified RFC3339 instant");
  }
  const signature = fingerprint({ ...input, dependencies, message });
  const id = "wait_" + createHash("sha256").update(JSON.stringify([key(input.owner), input.requestId ?? signature])).digest("hex").slice(0, 32);
  return { legacyId: id, requestKey: "resume-after:" + id, owner: { ...input.owner }, dependencies, message, fingerprint: signature };
}
function nativeOwner(value: unknown): SessionRef {
  const owner = object(value);
  if (!exact(owner.harness) || !exact(owner.native_session_id) || !exact(owner.node_ref) || !exact(owner.instance_ref)) throw new Error("canonical_wait_owner_invalid");
  return { harness: owner.harness, sessionId: owner.native_session_id,
    ...(owner.node_ref === "claude-web" ? { hostId: owner.node_ref } : {}),
  };
}
function projection(value: unknown, epoch: string) {
  const raw = object(value);
  const rule = object(raw.rule);
  const state = object(raw.wait);
  if (typeof raw.rule_ref !== "string" || !publicId(raw.rule_ref) || !exact(raw.session_ref)
    || !facadeKey(raw.request_key) || typeof raw.status !== "string" || !Object.hasOwn(phaseState, raw.status)
    || state.phase !== raw.status || typeof raw.created_at !== "string" || !validRfc3339Instant(raw.created_at)
    || !Number.isSafeInteger(raw.revision) || Number(raw.revision) < 1
    || !["timer", "session_completion"].includes(String(raw.kind)) || rule.kind !== raw.kind
    || typeof rule.wake_message !== "string" || !rule.wake_message.trim() || rule.wake_message.length > 16000
    || !Array.isArray(raw.dependencies)) throw new Error("canonical_wait_projection_invalid");
  const owner = nativeOwner(raw.owner);
  const dependencies: SessionRef[] = [];
  const dependencyTurns: Record<string, string> = {};
  const canonicalDependencies: string[] = [];
  for (const value of raw.dependencies) {
    const dependency = object(value);
    const native = nativeOwner(dependency.owner);
    if (!exact(dependency.session_ref) || !exact(dependency.native_turn_id)) throw new Error("canonical_wait_dependency_invalid");
    dependencies.push(native);
    dependencyTurns[key(native)] = dependency.native_turn_id;
    canonicalDependencies.push(dependency.session_ref);
  }
  let trigger: WaitTrigger | undefined;
  let scheduledAt: string | undefined;
  if (rule.kind === "timer") {
    const nativeTrigger = object(rule.trigger);
    if (dependencies.length !== 0 || typeof raw.due_at !== "string" || !validRfc3339Instant(raw.due_at)
      || !Number.isSafeInteger(raw.due_unix_ms) || Date.parse(raw.due_at) !== raw.due_unix_ms) throw new Error("canonical_wait_due_invalid");
    if (nativeTrigger.kind === "delay" && Number.isSafeInteger(nativeTrigger.delay_ms) && Number(nativeTrigger.delay_ms) > 0) {
      trigger = { kind: "delay", delayMs: Number(nativeTrigger.delay_ms) };
    } else if (nativeTrigger.kind === "at" && typeof nativeTrigger.at === "string" && validRfc3339Instant(nativeTrigger.at)) {
      trigger = { kind: "at", at: nativeTrigger.at };
    } else throw new Error("canonical_wait_trigger_invalid");
    scheduledAt = raw.due_at;
  } else {
    if (!Array.isArray(rule.dependencies) || rule.dependencies.length < 1 || rule.dependencies.length > 32
      || !rule.dependencies.every(exact) || new Set(rule.dependencies).size !== rule.dependencies.length
      || JSON.stringify([...rule.dependencies].sort()) !== JSON.stringify(canonicalDependencies.sort())
      || raw.due_at !== null || raw.due_unix_ms !== null) throw new Error("canonical_wait_dependency_invalid");
  }
  const wait: WaitRecord = {
    id: raw.rule_ref, owner, dependencies, message: rule.wake_message, createdAt: raw.created_at,
    state: phaseState[raw.status]!, completed: {}, ...(trigger ? { trigger, scheduledAt } : {}),
    ...(dependencies.length ? { dependencyTurns } : {}),
    ...(rule.binding ? { humanRequestId: object(rule.binding).human_request_id as string, expiresAt: object(rule.binding).expires_at as string } : {}),
    ...(typeof state.detail === "string" ? { reason: state.detail } : {}),
    canonical: { ruleRef: raw.rule_ref, epoch, phase: raw.status, requestKey: raw.request_key, sessionRef: raw.session_ref,
      ...(typeof state.delivery_task === "string" ? { deliveryTask: state.delivery_task } : {}) },
  };
  if (raw.status === "confirmed") wait.delivery = { status: "accepted" };
  if (["dispatching", "waiting_receipt", "delivery_unknown"].includes(raw.status)) wait.delivery = { status: "ambiguous", reason: wait.reason };
  if (raw.status === "rejected") wait.delivery = { status: "rejected", reason: wait.reason };
  return { raw, wait, rule };
}
export class CanonicalWaitClient implements WaitBackend {
  readonly authority = "canonical" as const;
  constructor(private readonly client: CanonicalAutomationClient) {}
  async canonicalReadiness(scope: "preflight" | "operational" = "operational"): Promise<{ config: string; config_sha256: string; epoch: string; authority: string; writer_drain_sha256: string; quarantine?: import("./canonical-quarantine.js").CanonicalQuarantineStatus }> {
    const { canonicalClientBinding } = await import("./canonical-herder.js");
    const binding = canonicalClientBinding(this.client);
    if (!binding) throw new Error("canonical_client_binding_unavailable");
    await this.client.assertCurrent();
    const { canonicalMigrationStatus } = await import("./canonical-herder.js");
    const quarantine = await canonicalMigrationStatus(this.client, scope === "operational");
    await this.client.assertCurrent();
    return { ...binding, epoch: this.client.epoch, authority: this.client.config.authority,
      writer_drain_sha256: this.client.config.writer_drain.sha256, ...(quarantine ? { quarantine } : {}) };
  }
  private async readCanonical(id: string): Promise<ReturnType<typeof projection> | null> {
    try {
      const result = projection(await this.client.call("automation_get", { rule_ref: id }), this.client.epoch);
      if (result.wait.id !== id) throw new Error("canonical_wait_identity_mismatch");
      return result;
    } catch (error) {
      if (error instanceof CanonicalHerderError && error.code === "rule_not_found" && error.effect === "none") return null;
      throw error;
    }
  }
  async register(input: WaitRequest): Promise<WaitRecord> {
    const normalized = canonicalResumeRequest(input);
    const retained = await readRetainedResumeAfter(this.client);
    const existing = retained.waits.find(wait => wait.id === normalized.legacyId);
    if (existing) {
      if (fingerprint(existing) !== normalized.fingerprint) throw new Error("Retry id belongs to a different retained wait");
      return existing;
    }
    await requireCanonicalMigrationReady(this.client);
    const [ownerRef, ...dependencies] = await Promise.all([
      this.resolveOwner(normalized.owner),
      ...normalized.dependencies.map(ref => this.client.resolveNative(ref.harness, ref.sessionId, ref.hostId)),
    ]);
    const binding = input.humanRequestId !== undefined || input.expiresAt !== undefined ? { ...(input.humanRequestId !== undefined && { human_request_id: input.humanRequestId }), expires_at: input.expiresAt } : undefined;
    const kind = input.trigger ? {
      kind: "scheduled", binding, trigger: input.trigger.kind === "delay" ? { kind: "delay", delay_ms: input.trigger.delayMs }
        : { kind: "at", at: input.trigger.at },
    } : { kind: "sessions", binding, dependencies: dependencies.map(ref => ref.sessionRef).sort() };
    const result = projection(await this.client.call("wait_register", {
      session_ref: ownerRef, request_key: normalized.requestKey, kind, wake_message: normalized.message,
    }), this.client.epoch);
    if (result.raw.session_ref !== ownerRef || result.raw.request_key !== normalized.requestKey
      || result.wait.message !== normalized.message || !isDeepStrictEqual(result.wait.trigger, input.trigger)
      || !isDeepStrictEqual(result.rule.binding, binding) || !isDeepStrictEqual(result.rule.dependencies, kind.dependencies) || !this.ownerMatches(result, normalized.owner)) {
      throw new Error("canonical_wait_admission_identity_mismatch");
    }
    return result.wait;
  }
  private async resolveOwner(owner: SessionRef): Promise<string> {
    return cloudWaitRef(owner) ?? (await this.client.resolveNative(owner.harness, owner.sessionId, owner.hostId)).sessionRef;
  }
  private ownerMatches(result: ReturnType<typeof projection>, owner: SessionRef): boolean {
    const actual = result.wait.owner;
    return actual.harness === owner.harness && actual.sessionId === owner.sessionId
      && (actual.hostId !== undefined || owner.hostId !== undefined
        ? object(result.raw.owner).node_ref === owner.hostId : true);
  }
  async get(id: string): Promise<WaitRecord | null> {
    if (legacyId(id)) return (await readRetainedResumeAfter(this.client)).waits.find(wait => wait.id === id) ?? null;
    if (!publicId(id)) throw new Error("Invalid wait id");
    return (await this.readCanonical(id))?.wait ?? null;
  }
  async list(): Promise<WaitRecord[]> {
    const [retained, listed] = await Promise.all([
      readRetainedResumeAfter(this.client), this.client.call("automation_list", {}),
    ]);
    if (listed.complete !== true || !Array.isArray(listed.rules)) throw new Error("canonical_wait_list_incomplete");
    const waits: WaitRecord[] = [...retained.waits];
    const ids = new Set(waits.map(wait => wait.id));
    for (const value of listed.rules) {
      const row = object(value);
      if (!facadeKey(row.request_key)) continue;
      const result = projection(row, this.client.epoch);
      if (ids.has(result.wait.id)) throw new Error("canonical_wait_list_ambiguous");
      ids.add(result.wait.id); waits.push(result.wait);
    }
    return waits.sort((a, b) => a.id.localeCompare(b.id));
  }
  async cancel(id: string, owner: SessionRef): Promise<WaitRecord | null> {
    if (legacyId(id)) {
      const retained = await this.get(id);
      if (!retained) return null;
      if (key(retained.owner) !== key(owner)) throw new Error("Only the waiting session may cancel this wait");
      throw new Error("canonical_retained_wait_requires_reconciliation");
    }
    if (!publicId(id)) throw new Error("Invalid wait id");
    const before = await this.readCanonical(id);
    if (!before) return null;
    if (before.wait.id !== id || !this.ownerMatches(before, owner)) throw new Error("Only the waiting session may cancel this wait");
    const resolved = await this.resolveOwner(owner);
    if (resolved !== before.raw.session_ref) throw new Error("canonical_wait_owner_changed");
    const after = projection(await this.client.call("automation_delete", {
      rule_ref: id, revision: before.raw.revision,
    }), this.client.epoch);
    if (after.wait.id !== id || after.raw.session_ref !== before.raw.session_ref) throw new Error("canonical_wait_cancel_identity_mismatch");
    return after.wait;
  }
  async invalidateByHumanRequest(id: string): Promise<number> {
    const active = (await this.list()).filter(w => w.canonical && w.humanRequestId === id && w.state === "waiting");
    for (const w of active) await this.cancel(w.id, w.owner);
    return active.length;
  }
}
export interface SessionRef { harness: string; sessionId: string; hostId?: string }
export type WaitTrigger = { kind: "delay"; delayMs: number } | { kind: "at"; at: string };
export interface WaitRequest { owner: SessionRef; dependencies?: SessionRef[]; message?: string; requestId?: string; trigger?: WaitTrigger; humanRequestId?: string; expiresAt?: string; }
export interface WaitRecord { id: string; owner: SessionRef; dependencies: SessionRef[]; trigger?: WaitTrigger; scheduledAt?: string; humanRequestId?: string; expiresAt?: string; message: string; createdAt: string;
  state: "waiting" | "dispatching" | "resumed" | "cancelled" | "delivery_unknown" | "delivery_failed" | "delivery_blocked";
  completed: Record<string, { at: string; outcome: string; turnId?: string }>; reason?: string;
  dependencyTurns?: Record<string, string>;
  delivery?: { status: "accepted" | "rejected" | "failed" | "ambiguous"; reason?: string; receipt?: Record<string, unknown> };
  canonical?: { ruleRef: string; epoch: string; phase: string; requestKey: string; sessionRef: string; deliveryTask?: string };
  migration?: { epoch: string; retained: true; dispatchBlocked: true; recordSha256: string };
}
export interface WaitBackend {
  readonly authority?: "canonical";
  register(input: WaitRequest): Promise<WaitRecord>;
  get(id: string): Promise<WaitRecord | null>;
  list(): Promise<WaitRecord[]>;
  cancel(id: string, owner: SessionRef): Promise<WaitRecord | null>;
  invalidateByHumanRequest(requestId: string, reason: string): Promise<number>;
}
export const DEFAULT_WAIT_MESSAGE = "Указанные сессии закончили выполнение. Продолжи исходную задачу: проверь их результаты, подтяни изменения, сведи PR и повтори необходимые тесты. Завершение сессии само по себе не означает зелёный результат.";
export function validRfc3339Instant(value:string):boolean{
  const match=/^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(Z|[+-](\d{2}):(\d{2}))$/.exec(value);
  if(!match)return false;
  const [,year,month,day,hour,minute,second,zone,offsetHour,offsetMinute]=match;
  if(zone==="-00:00")return false;
  const y=Number(year),m=Number(month),d=Number(day),h=Number(hour),min=Number(minute),s=Number(second);
  const check=new Date(0);check.setUTCFullYear(y,m-1,d);check.setUTCHours(h,min,s,0);
  if(check.getUTCFullYear()!==y||check.getUTCMonth()!==m-1||check.getUTCDate()!==d||h>23||min>59||s>59)return false;
  if(zone!=="Z"&&(Number(offsetHour)>23||Number(offsetMinute)>59))return false;
  return Number.isFinite(Date.parse(value));
}
