import { readFile, realpath, stat } from "node:fs/promises";
import { resolve } from "node:path";
import { hostname } from "node:os";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { z } from "zod";
import type { McpServer } from "@modelcontextprotocol/server";
import { projectReleaseLeases, type ProjectReleaseLeaseStore } from "../project-release-lease.js";
import { callerSessionFromMcpContext, type CallerSession } from "./caller-session.js";

const run = promisify(execFile);
/** All worktrees of a repository share its git common directory. */
export async function releaseProject(cwd: string): Promise<string> {
  const path = await realpath(cwd);
  // The MCP child may be root while the repository belongs to a regular user.
  // Run Git as that directory owner, preserving Git's own ownership checks.
  // Do not change safe.directory or mutate the repository.
  const owner = await stat(path);
  const options = process.geteuid?.() === 0
    ? { timeout: 5000, uid: owner.uid, gid: owner.gid }
    : { timeout: 5000 };
  const { stdout } = await run("git", ["-C", path, "rev-parse", "--git-common-dir"], options);
  return realpath(resolve(path, stdout.trim()));
}
const ownerSchema = z.object({
  hostId: z.string().min(1).max(256),
  harness: z.string().min(1).max(64),
  nativeSessionId: z.string().min(1).max(256),
  process: z.object({
    pid: z.number().int().gt(1),
    bootId: z.string().min(1).max(256),
    startTicks: z.number().int().positive(),
  }).strict().optional(),
}).strict();
const schema = z.object({
  action: z.enum(["acquire", "renew", "release", "status", "check"]),
  cwd: z.string().min(1).max(4096),
  owner: ownerSchema.optional(),
  ttlSeconds: z.number().int().min(30).max(1800).optional(),
  deploymentTarget: z.object({ fleetDir: z.string().min(1).max(4096), unit: z.string().regex(/^[A-Za-z0-9_.@-]+$/) }).strict().optional()
    .describe("Select an exact deployment target for this lease action. Omit to use the sealed project's default. A legacy ledger has one lease per project."),
  token: z.string().regex(/^[a-f0-9]{64}$/).optional(),
  fence: z.number().int().positive().optional(),
}).strict();
async function currentProcessIdentity() {
  if (process.platform !== "linux") return undefined;
  try {
    const [bootId, statText] = await Promise.all([
      readFile("/proc/sys/kernel/random/boot_id", "utf8"),
      readFile("/proc/" + process.pid + "/stat", "utf8"),
    ]);
    const closingParen = statText.lastIndexOf(")");
    if (closingParen < 0) return undefined;
    const fields = statText.slice(closingParen + 2).trim().split(/\s+/);
    const startTicks = Number(fields[19]);
    if (!Number.isSafeInteger(startTicks) || startTicks <= 0) return undefined;
    return { pid: process.pid, bootId: bootId.trim(), startTicks };
  } catch {
    return undefined;
  }
}

function sameCallerOwner(owner: { hostId: string; harness: string; nativeSessionId: string }, caller: CallerSession) {
  return owner.hostId === hostname() && owner.harness === caller.harness && owner.nativeSessionId === caller.sessionId;
}

async function bindOwner(owner: z.infer<typeof ownerSchema> | undefined, caller: CallerSession | null) {
  if (!caller) return owner;
  if (owner && !sameCallerOwner(owner, caller)) throw new Error("release_lease_caller_identity_mismatch");
  return {
    hostId: hostname(),
    harness: caller.harness,
    nativeSessionId: caller.sessionId,
    process: await currentProcessIdentity(),
  };
}

export async function executeProjectRelease(input: unknown, store: ProjectReleaseLeaseStore, caller: CallerSession | null = null) {
    const args = schema.parse(input);
    const project = await releaseProject(args.cwd);
    const owner = await bindOwner(args.owner, caller);
    const deploymentTarget = args.deploymentTarget && {
      fleetDir: await realpath(args.deploymentTarget.fleetDir), unit: args.deploymentTarget.unit,
    };
    let result: unknown;
    if (args.action === "status") result = await store.status(project, deploymentTarget);
    else {
      if (!owner) throw new Error("release_lease_owner_required");
      if (owner.hostId !== hostname()) throw new Error("release_lease_use_owner_authority_host");
      if (args.action === "acquire") {
        result = await store.acquire(project, owner, args.ttlSeconds, deploymentTarget);
      }
      else {
        if (!args.token || !args.fence) throw new Error("release_lease_proof_required");
        const proof = { owner, token: args.token, fence: args.fence, ...(deploymentTarget && { deploymentTarget }) };
        result = args.action === "renew" ? await store.renew(project, proof, args.ttlSeconds)
          : args.action === "release" ? await store.release(project, proof) : await store.check(project, proof);
      }
    }
    return { authorityHost: hostname(), project, ...result as object };
}

export function registerProjectReleaseTools(server: McpServer, store: ProjectReleaseLeaseStore = projectReleaseLeases) {
  server.registerTool("project_release_lease", {
    description: "Compatibility facade for project release ownership. A reviewed sealed authority maps the canonical Git common directory and exact deployment target to one generic Herder resource; all claims and renewals then use the Rust resource store. An unsealed existing ledger keeps its prior behavior until reviewed migration. Worktrees share one project key. Owner is attribution under existing MCP authorization, not authentication. New owner records may include process:{pid,bootId,startTicks} alongside the native session; when release occupancy is explicitly enabled that identity is required and checked. Release occupancy is best-effort coordination and does not block an operator-authorized rollout when the controller is disabled or unavailable. The supported tactical bypass covers occupancy only and still requires exact target identity, source and artifact hashes, process-generation verification, revision CAS, rollback evidence and live-consumer verification. It never grants merge or deployment authorization and never gates session recovery. A lease grants no command, merge or deployment authorization.",
    inputSchema: schema,
  }, async (args, context) => {
    const result = await executeProjectRelease(args, store, callerSessionFromMcpContext(context));
    return { content: [{ type: "text" as const, text: JSON.stringify(result) }] };
  });
  server.registerTool("project_integration", {
    description: "Inspect durable last-worker integration follow-up and project worktrees. Claim under an owned release lease, integrate known changes via authorized PRs, verify the whole project, then finish with evidence/blockers. Cleanup removes only exact merged clean inactive linked worktrees, never branches or unknown/active/dirty artifacts. No merge authorization is granted.",
    inputSchema: z.object({
      action: z.enum(["status", "inventory", "claim", "finish", "cleanup"]),
      cwd: z.string().min(1), target: z.string().min(1).default("main"),
      owner: ownerSchema.optional(), token: z.string().regex(/^[a-f0-9]{64}$/).optional(),
      fence: z.number().int().positive().optional(), integrationId: z.string().optional(),
      path: z.string().optional(), expectedHead: z.string().regex(/^[a-f0-9]{40,64}$/).optional(),
      blockers: z.array(z.string().max(2000)).max(100).optional(), verification: z.string().min(1).max(8000).optional(),
    }).strict(),
  }, async args => {
    const project = await releaseProject(args.cwd);
    const { inventoryProjectWorktrees, cleanupProjectWorktree } = await import("../project-worktree-inventory.js");
    let result: unknown;
    if (args.action === "status") result = await store.integrationStatus(project);
    else if (args.action === "inventory") result = await inventoryProjectWorktrees(args.cwd, args.target);
    else {
      if (!args.owner || args.owner.hostId !== hostname() || !args.token || !args.fence || !args.integrationId)
        throw new Error("project_integration_local_owner_proof_required");
      const proof = { owner: args.owner, token: args.token, fence: args.fence };
      if (args.action === "claim") result = await store.claimIntegration(project, proof, args.integrationId);
      else if (args.action === "finish") {
        if (!args.verification) throw new Error("project_integration_verification_evidence_required");
        result = await store.finishIntegration(project, proof, args.integrationId, args.blockers || [], args.verification);
      } else {
        if (!args.path || !args.expectedHead) throw new Error("project_integration_exact_worktree_required");
        const path = await realpath(args.path);
        result = await store.withIntegrationCleanup(project, proof, args.integrationId, path,
          () => cleanupProjectWorktree(args.cwd, { path, expectedHead: args.expectedHead!, target: args.target, verifiedInactive: true }), args.target);
      }
    }
    return { content: [{ type: "text" as const, text: JSON.stringify(result) }] };
  });
}
