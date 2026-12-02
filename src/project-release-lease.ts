import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { homedir } from "node:os";
import { createHash, randomBytes } from "node:crypto";
import { legacyQueueCall } from "./project-release-queue.js";
import lockfile from "proper-lockfile";
import { execFileSync } from "node:child_process";
import { canonicalAuthority, canonicalCall, readCanonicalAuthority, withCanonicalGuard, type CanonicalReleaseAuthority } from "./project-release-canonical.js";
import { liveReleaseOccupancyEnabled } from "./harness-runtime-settings.js";

export interface ReleaseProcessIdentity { pid: number; bootId: string; startTicks: number }
export interface ReleaseOwner { hostId: string; harness: string; nativeSessionId: string; process?: ReleaseProcessIdentity }
export interface DeploymentTarget { fleetDir: string; unit: string }
export interface ReleaseLease {
  project: string; deploymentTarget?: DeploymentTarget; owner: ReleaseOwner; fence: number; acquiredAt: number; expiresAt: number;
}
interface StoredLease extends ReleaseLease { tokenHash: string; queueId?: string }
export interface IntegrationSession { owner: ReleaseOwner; cwd: string; at: number; state: "active" | "ended" }
export interface ProjectIntegration {
  id: string; fingerprint: string; state: "pending" | "claimed" | "blocked" | "done";
  owner: ReleaseOwner; createdAt: number; updatedAt: number; claimFence?: number;
  inventory: unknown; verification?: string; blockers?: string[]; wakeId?: string;
}
interface ProjectState { fence: number; lease?: StoredLease; sessions?: Record<string, IntegrationSession>; integration?: ProjectIntegration }
interface State { version: 1 | 2; projects: Record<string, ProjectState> }
export interface ReleaseStatus {
  deploymentInProgress: boolean; lease: ReleaseLease | null; remainingSeconds: number; nextFence: number;
  contact: { tool: string; hostId: string; harness: string; sessionId: string } | null;
  resourceRef?: string; revision?: number; deploymentTarget?: DeploymentTarget | null; canonicalBusy?: boolean; currentClaim?: unknown;
  releaseOccupancyEnabled?: boolean; disabled?: boolean; reason?: string;
}
export type ReleaseAcquisition = { acquired: true; lease: ReleaseLease; token: string }
  | { acquired: false; lease: ReleaseLease | null; remainingSeconds: number; canonicalBusy?: boolean; currentClaim?: unknown;
      disabled?: boolean; bypassed?: boolean; reason?: string };
const processKey = (process?: ReleaseProcessIdentity) => process
  ? [process.pid, process.bootId, process.startTicks]
  : null;
const ownerKey = (owner: ReleaseOwner) => JSON.stringify([owner.hostId, owner.harness, owner.nativeSessionId, processKey(owner.process)]);
export interface ReleaseProof { owner: ReleaseOwner; fence: number; token: string; deploymentTarget?: DeploymentTarget }
function requireDeploymentTarget(lease: ReleaseLease, requested?: DeploymentTarget) {
  if (requested && (lease.deploymentTarget?.fleetDir !== requested.fleetDir || lease.deploymentTarget?.unit !== requested.unit))
    throw new Error("release_lease_target_mismatch");
}
const sameOwner = (a: ReleaseOwner, b: ReleaseOwner) => a.hostId === b.hostId
  && a.harness === b.harness
  && a.nativeSessionId === b.nativeSessionId
  && JSON.stringify(processKey(a.process)) === JSON.stringify(processKey(b.process));
const hash = (s: string) => createHash("sha256").update(s).digest("hex");
const targetLockKey = (target: { fleetDir: string; unit: string }) => hash(`${target.fleetDir}\0${target.unit}`);
const publicLease = (lease: StoredLease): ReleaseLease => {
  const { tokenHash: _, queueId: _id, ...safe } = lease; return safe;
};

/** Version 1 remains intact until an explicit drained cutover. A sealed version 2
 * ledger routes every lease operation to canonical Rust claims; only advisory
 * lifecycle/integration metadata stays here. It never dual-writes ownership. */
export class ProjectReleaseLeaseStore {
  constructor(
    readonly file = process.env.AGENT_HERDER_RELEASE_LEASES || join(homedir(), ".local/state/agent-herder/project-release-leases.json"),
    readonly now: () => number = Date.now,
    readonly requireExisting = false,
  ) {}
  private async transaction<T>(fn: (state: State) => T | Promise<T>, allowCanonical = true): Promise<T> {
    await mkdir(dirname(this.file), { recursive: true });
    const unlock = await lockfile.lock(this.file, { realpath: false, stale: 30000, retries: { retries: 30, minTimeout: 10, maxTimeout: 100 } });
    try {
      let state: State;
      try { state = JSON.parse(await readFile(this.file, "utf8")); }
      catch (error) { if (this.requireExisting || (error as NodeJS.ErrnoException).code !== "ENOENT") throw error; state = { version: 1, projects: {} }; }
      if (![1, 2].includes(state.version) || !state.projects || typeof state.projects !== "object") throw new Error("release_lease_state_invalid");
      const canonical = canonicalAuthority(state);
      if (canonical && !allowCanonical) throw new Error("release_authority_changed_retry");
      const result = await fn(state);
      if (canonical) canonicalAuthority(state);
      const temp = this.file + "." + randomBytes(8).toString("hex") + ".tmp";
      await writeFile(temp, JSON.stringify(state), { mode: 0o600 });
      await rename(temp, this.file);
      return result;
    } finally { await unlock(); }
  }
  /** Probe the same OS lock held for the complete rollout, including cleanup.
   * Called under the short ledger lock. Python waits for that ledger lock after
   * taking its OS lock, so no admitted mutation can race initial admission. */
  private deploying(lease?: Pick<ReleaseLease, "deploymentTarget">): boolean {
    if (!lease?.deploymentTarget) return false;
    const path = join(dirname(this.file), "deploy-unit-" + targetLockKey(lease.deploymentTarget) + ".lock");
    const result = execFileSync("python3", ["-c", [
      "import os,fcntl,sys",
      "fd=os.open(sys.argv[1],os.O_CREAT|os.O_RDWR,0o600)",
      "try:",
      " fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)",
      " print('free')",
      "except BlockingIOError: print('busy')",
      "finally: os.close(fd)",
    ].join("\n"), path], { encoding: "utf8", timeout: 5000 }).trim();
    if (result !== "busy" && result !== "free") throw new Error("release_deployment_lock_probe_failed");
    return result === "busy";
  }
  private retire(value: { lease?: StoredLease }) {
    if (this.deploying(value.lease)) {
      // Preserve the fence for this rollout's conditional cleanup. Expiry asks
      // it to abort; another session cannot acquire until the OS lock closes.
      value.lease!.expiresAt = Math.min(value.lease!.expiresAt, this.now());
    } else delete value.lease;
  }
  private live(state: State, project: string) {
    const lease = state.projects[project]?.lease;
    return lease && lease.expiresAt > this.now() ? lease : undefined;
  }
  private ttl(seconds: number) {
    if (!Number.isInteger(seconds) || seconds < 30 || seconds > 1800) throw new Error("release_lease_ttl_invalid");
    return seconds * 1000;
  }
  private require(state: State, project: string, proof: ReleaseProof): StoredLease {
    const lease = this.live(state, project);
    if (!lease || lease.fence !== proof.fence || !sameOwner(lease.owner, proof.owner) || lease.tokenHash !== hash(proof.token)) throw new Error("release_lease_not_owned_or_expired");
    requireDeploymentTarget(lease, proof.deploymentTarget);
    return lease;
  }
  private async bypassProof(authority: CanonicalReleaseAuthority | undefined, project: string, proof: ReleaseProof) {
    if (liveReleaseOccupancyEnabled()) return false;
    if (authority) {
      // Never send a mutation with the local switch off. Only an explicit
      // bypass from the sealed authority preserves the old proof-less path.
      const result = await canonicalCall<{ bypassed?: boolean }>(authority, { action: "check", project, ...proof });
      if (result.bypassed !== true) throw new Error("release_occupancy_disabled");
    }
    return true;
  }
  private async requireIntegrationLease(state: State, project: string, proof: ReleaseProof): Promise<ReleaseLease | null> {
    const authority = canonicalAuthority(state);
    const { owner, token, fence } = proof;
    const defaultProof = { owner, token, fence };
    if (await this.bypassProof(authority, project, defaultProof)) return null;
    if (!authority) return this.require(state, project, proof);
    // Project-wide integration always checks the default mapping. A selector on
    // a saved proof can confirm that lease, but cannot choose another resource.
    const lease = await canonicalCall<ReleaseLease | { bypassed: true }>(authority, { action: "check", project, ...defaultProof });
    if ("bypassed" in lease) return null;
    requireDeploymentTarget(lease, proof.deploymentTarget);
    return lease;
  }
  /** The Rust file owns admission. Keep proof metadata for legacy rollout readers. */
  async legacyQueue(action: "status" | "acquire" | "check" | "release" | "renew", project: string,
    owner?: ReleaseOwner, ttlSeconds = 300, target?: DeploymentTarget, proof?: ReleaseProof) {
    return this.transaction(async state => {
      const record = state.projects[project] ||= { fence: 0 };
      const previous = record.lease;
      if (proof) {
        if (!previous || previous.fence !== proof.fence || !sameOwner(previous.owner, proof.owner)
          || previous.tokenHash !== hash(proof.token)) throw new Error("release_lease_not_owned_or_expired");
        requireDeploymentTarget(previous, target);
      }
      const now = this.now();
      const acquired = Math.floor((previous?.acquiredAt ?? now) / 1000);
      const legacy = previous && { queue_id: previous.queueId ?? "legacy-" + previous.fence, session_id: previous.owner.nativeSessionId,
        enqueued_at: acquired, granted_at: acquired, ttl: Math.ceil(previous.expiresAt / 1000) - acquired };
      const result = await legacyQueueCall({ action, resource: project, session: owner?.nativeSessionId,
        now: Math.floor(now / 1000), ttl: ttlSeconds, id: randomBytes(16).toString("hex"), legacy });
      if (result.lease === "unavailable_proceeding") return result;
      if (action === "status" || action === "check") {
        const lease = previous && previous.owner.nativeSessionId === result.holder?.session_id
          ? { ...publicLease(previous), expiresAt: result.holder.expires_at * 1000 } : null;
        if (lease) requireDeploymentTarget(lease, target);
        if (action === "check") {
          if (!lease) throw new Error("release_lease_not_owned_or_expired");
          return { ...lease, files: result.files };
        }
        return { ...result, lease, nextFence: record.fence + 1, deploymentInProgress: this.deploying(previous),
          remainingSeconds: Math.max(0, (result.holder?.expires_at ?? 0) - Math.floor(now / 1000)),
          contact: lease && { tool: "SendMessage", hostId: lease.owner.hostId, harness: lease.owner.harness, sessionId: lease.owner.nativeSessionId } };
      }
      if (action === "release") {
        delete record.lease;
        return { ...result, released: true };
      }
      if (action === "renew" && previous) {
        if (result.status !== "granted") throw new Error("release_lease_not_owned_or_expired");
        previous.expiresAt = result.expires_at! * 1000;
        return { ...publicLease(previous), files: result.files };
      }
      if (result.status !== "granted") return { ...result, acquired: false };
      if (previous && result.queue_id === (previous.queueId ?? "legacy-" + previous.fence)) {
        return { ...result, acquired: true, lease: publicLease(previous) };
      }
      const token = randomBytes(32).toString("hex");
      const lease: StoredLease = { project, queueId: result.queue_id, owner: owner!, fence: ++record.fence, tokenHash: hash(token),
        acquiredAt: now, expiresAt: result.expires_at! * 1000, ...(target && { deploymentTarget: target }) };
      record.lease = lease;
      return { ...result, acquired: true, token, lease: publicLease(lease) };
    }, false);
  }
  async acquire(project: string, owner: ReleaseOwner, ttlSeconds = 300, deploymentTarget?: DeploymentTarget): Promise<ReleaseAcquisition> {
    const authority = await readCanonicalAuthority(this.file);
    if (!liveReleaseOccupancyEnabled()) {
      if (authority) await canonicalCall(authority, { action: "status", project, deploymentTarget });
      return { acquired: false, lease: null, remainingSeconds: 0, disabled: true, bypassed: true, reason: "release_occupancy_disabled" };
    }
    const ttl = this.ttl(ttlSeconds);
    if (authority) return canonicalCall<ReleaseAcquisition>(authority, {
      action: "acquire", project, owner, ttlSeconds, deploymentTarget,
      // One IPC request keeps its nonce stable even if the bridge response is lost.
      token: randomBytes(32).toString("hex"),
    });
    return this.transaction(state => {
      const previous = state.projects[project]?.lease;
      const held = this.live(state, project) || (this.deploying(previous) ? previous : undefined);
      if (held) return { acquired: false as const, lease: publicLease(held), remainingSeconds: Math.max(0, Math.ceil((held.expiresAt - this.now()) / 1000)) };
      if (deploymentTarget && this.deploying({ deploymentTarget })) throw new Error("release_target_deployment_in_progress");
      const token = randomBytes(32).toString("hex");
      const fence = (state.projects[project]?.fence || 0) + 1;
      const lease: StoredLease = { project, ...(deploymentTarget ? { deploymentTarget } : {}), owner, fence, acquiredAt: this.now(), expiresAt: this.now() + ttl, tokenHash: hash(token) };
      state.projects[project] = { ...state.projects[project], fence, lease };
      return { acquired: true as const, lease: publicLease(lease), token };
    }, false);
  }
  async status(project: string, deploymentTarget?: DeploymentTarget): Promise<ReleaseStatus> {
    const authority = await readCanonicalAuthority(this.file);
    if (authority) return canonicalCall<ReleaseStatus>(authority, { action: "status", project, deploymentTarget });
    if (!liveReleaseOccupancyEnabled()) {
      return { deploymentInProgress: false, lease: null, remainingSeconds: 0, nextFence: 0,
        contact: null, releaseOccupancyEnabled: false, disabled: true, reason: "release_occupancy_disabled" };
    }
    return this.transaction(state => {
      const previous = state.projects[project]?.lease;
      const deploymentInProgress = this.deploying(previous);
      const lease = this.live(state, project) || (deploymentInProgress ? previous : undefined);
      if (lease) requireDeploymentTarget(lease, deploymentTarget);
      return { deploymentInProgress, lease: lease ? publicLease(lease) : null, remainingSeconds: lease ? Math.max(0, Math.ceil((lease.expiresAt - this.now()) / 1000)) : 0,
        nextFence: (state.projects[project]?.fence || 0) + 1,
        contact: lease ? { tool: "SendMessage", hostId: lease.owner.hostId, harness: lease.owner.harness, sessionId: lease.owner.nativeSessionId } : null };
    }, false);
  }
  async renew(project: string, proof: ReleaseProof, ttlSeconds = 300) {
    const authority = await readCanonicalAuthority(this.file);
    if (await this.bypassProof(authority, project, proof)) return { bypassed: true, disabled: true, reason: "release_occupancy_disabled" };
    const ttl = this.ttl(ttlSeconds);
    if (authority) return canonicalCall<ReleaseLease>(authority, { action: "renew", project, ...proof, ttlSeconds });
    return this.transaction(state => { const lease = this.require(state, project, proof); lease.expiresAt = this.now() + ttl; return publicLease(lease); }, false);
  }
  async release(project: string, proof: ReleaseProof) {
    const authority = await readCanonicalAuthority(this.file);
    if (await this.bypassProof(authority, project, proof)) return { released: false, bypassed: true, disabled: true, reason: "release_occupancy_disabled" };
    if (authority) return canonicalCall<{ released: boolean }>(authority, { action: "release", project, ...proof });
    return this.transaction(async state => {
      const lease = this.require(state, project, proof);
      if (lease.queueId) {
        await legacyQueueCall({ action: "release", resource: project, session: lease.owner.nativeSessionId,
          now: Math.floor(this.now() / 1000), ttl: 0, id: lease.queueId });
      }
      this.retire(state.projects[project]!);
      return { released: true };
    }, false);
  }
  async check(project: string, proof: ReleaseProof) {
    const authority = await readCanonicalAuthority(this.file);
    if (await this.bypassProof(authority, project, proof)) return { bypassed: true, disabled: true, reason: "release_occupancy_disabled" };
    if (authority) return canonicalCall<ReleaseLease>(authority, { action: "check", project, ...proof });
    return this.transaction(state => publicLease(this.require(state, project, proof)), false);
  }
  /** Durable participation mirrors existing lifecycle reports, not an inventory poll.
   * Missing terminal timestamps cannot prove inactivity and are retained active. */
  async projectLifecycle(project: string, owner: ReleaseOwner, cwd: string, event: "active" | "ended", at: number | null) {
    return this.transaction(state => {
      const value = state.projects[project] ||= { fence: 0 };
      const sessions = value.sessions ||= {};
      const key = ownerKey(owner), previous = sessions[key];
      if (event === "ended" && (at === null || !previous || at < previous.at)) return { accepted: false };
      const observedAt = at ?? this.now();
      if (previous && observedAt < previous.at) return { accepted: false };
      sessions[key] = { owner, cwd, state: event, at: observedAt };
      // Starting another worker invalidates an earlier "last worker" claim.
      if (event === "active" && value.integration
          && ["claimed", "pending"].includes(value.integration.state)
          && !sameOwner(value.integration.owner, owner)) {
        value.integration.state = "pending"; delete value.integration.claimFence;
        value.integration.id = "integration_" + randomBytes(16).toString("hex");
        value.integration.owner = owner; delete value.integration.wakeId;
        value.integration.updatedAt = this.now();
      }
      return { accepted: true };
    });
  }
  async prepareIntegration(project: string, owner: ReleaseOwner, fingerprint: string, inventory: unknown) {
    return this.transaction(state => {
      const value = state.projects[project] ||= { fence: 0 };
      const sessions = Object.values(value.sessions || {});
      if (!sessions.length || sessions.some(s => s.state !== "ended")) return { prepared: false as const, reason: "project_sessions_active_or_unknown" };
      if (value.integration?.fingerprint === fingerprint) return { prepared: false as const, integration: value.integration };
      const integration: ProjectIntegration = { id: "integration_" + randomBytes(16).toString("hex"),
        fingerprint, state: "pending", owner, createdAt: this.now(), updatedAt: this.now(), inventory };
      value.integration = integration;
      return { prepared: true as const, integration };
    });
  }
  async integrationStatus(project: string) {
    return this.transaction(state => ({ integration: state.projects[project]?.integration ?? null,
      sessions: Object.values(state.projects[project]?.sessions || {}) }));
  }
  async pendingIntegrations(limit = 32) {
    return this.transaction(state => Object.entries(state.projects)
      .filter(([, value]) => value.integration?.state === "pending" && !value.integration.wakeId
        && Object.values(value.sessions || {}).length > 0
        && Object.values(value.sessions || {}).every(session => session.state === "ended"))
      .slice(0, limit).map(([project, value]) => ({ project, integration: value.integration! })));
  }
  async integrationWake(project: string, id: string, wakeId: string) {
    return this.transaction(state => {
      const item = state.projects[project]?.integration;
      if (!item || item.id !== id) throw new Error("project_integration_changed");
      item.wakeId = wakeId; item.updatedAt = this.now(); return item;
    });
  }
  async claimIntegration(project: string, proof: ReleaseProof, id: string) {
    return this.transaction(async state => {
      await this.requireIntegrationLease(state, project, proof);
      const value = state.projects[project]!, item = value.integration;
      if (!item || item.id !== id || item.state === "done") throw new Error("project_integration_not_pending");
      if (Object.values(value.sessions || {}).some(s => s.state === "active" && !sameOwner(s.owner, proof.owner)))
        throw new Error("project_integration_other_session_active");
      item.owner = proof.owner; item.state = "claimed"; item.claimFence = proof.fence; item.updatedAt = this.now();
      return item;
    });
  }
  async finishIntegration(project: string, proof: ReleaseProof, id: string, blockers: string[], verification?: string) {
    return this.transaction(async state => {
      await this.requireIntegrationLease(state, project, proof);
      const item = state.projects[project]?.integration;
      if (!item || item.id !== id || item.state !== "claimed" || item.claimFence !== proof.fence || !sameOwner(item.owner, proof.owner))
        throw new Error("project_integration_claim_changed");
      item.state = blockers.length ? "blocked" : "done"; item.blockers = blockers; item.verification = verification; item.updatedAt = this.now();
      return item;
    });
  }
  /** Hold the same ledger transaction through recheck+cleanup. Another cooperating
   * worker's start cannot race an admitted cleanup; unknown worktrees stay held. */
  async withIntegrationCleanup<T>(project: string, proof: ReleaseProof, id: string, cwd: string, cleanup: () => Promise<T>, target = "main") {
    if (!liveReleaseOccupancyEnabled() && !await readCanonicalAuthority(this.file)) return cleanup();
    return this.transaction(async state => {
      const ownedLease = await this.requireIntegrationLease(state, project, proof);
      if (!ownedLease) return cleanup();
      const value = state.projects[project]!, item = value.integration;
      if (!item || item.id !== id || item.state !== "claimed" || item.claimFence !== proof.fence || !sameOwner(item.owner, proof.owner))
        throw new Error("project_integration_claim_changed");
      const recordedTarget = (item.inventory as { target?: unknown })?.target;
      if (recordedTarget !== target) throw new Error("worktree_integration_target_mismatch");
      const sessions = Object.values(value.sessions || {});
      const occupants = sessions.filter(s => s.cwd === cwd);
      if (!occupants.length || occupants.some(s => s.state !== "ended") ||
          sessions.some(s => s.state === "active" && !sameOwner(s.owner, proof.owner)))
        throw new Error("worktree_activity_not_proven_inactive");
      const authority = canonicalAuthority(state);
      return authority ? withCanonicalGuard(authority, { project, ...proof, deploymentTarget: ownedLease.deploymentTarget }, cleanup) : cleanup();
    });
  }
  /** Called only by the existing trusted lifecycle controller, not exposed as a public bulk-release tool.
   * Timestamp limits prevent a delayed end event releasing a newer acquisition. */
  async endSession(owner: ReleaseOwner, endedAt: number) {
    // A session end cannot retire a claim delegated to a still-running process.
    // Canonical claims end through their supervisor, explicit release or TTL.
    if (await readCanonicalAuthority(this.file)) return { released: 0 };
    return this.transaction(state => {
      let released = 0;
      for (const value of Object.values(state.projects)) {
        if (value.lease && sameOwner(value.lease.owner, owner) && value.lease.acquiredAt <= endedAt) { this.retire(value); released++; }
      }
      return { released };
    }, false);
  }
}
export const projectReleaseLeases = new ProjectReleaseLeaseStore();

/** Missing/invalid event timestamps cannot prove which session generation ended. */
export function terminalReleaseAt(value: unknown, now = Date.now()): number | null {
  if (typeof value !== "string") return null;
  const at = Date.parse(value);
  return Number.isFinite(at) && at <= now ? at : null;
}
