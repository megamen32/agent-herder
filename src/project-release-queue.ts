import { readFile } from "node:fs/promises";
import type { DeploymentTarget } from "./project-release-lease.js";
import { execFile } from "node:child_process";
import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";
import { promisify } from "node:util";

export function leaseFiles(resource: string) {
  const configured = process.env.HERDER_LEASE_DIR;
  const dir = configured && isAbsolute(configured) ? configured : join(homedir(), ".herder/leases");
  const name = encodeURIComponent(resource).replace(/[!'()*~]/g, c => "%" + c.charCodeAt(0).toString(16).toUpperCase());
  return { lease: join(dir, name + ".lease"), queue: join(dir, name + ".queue") };
}

// Resolve diagnostics even when the registered bridge cannot start.
export async function mappedLeaseFiles(config: string, project: string, target?: DeploymentTarget) {
  try {
    const value = JSON.parse(await readFile(config, "utf8")) as { mappings: Array<{
      project: string; resource_ref: string; deployment_target?: DeploymentTarget; default_for_project?: boolean;
    }> };
    const routes = value.mappings.filter(m => m.project === project);
    const route = target ? routes.find(m => m.deployment_target?.fleetDir === target.fleetDir && m.deployment_target?.unit === target.unit)
      : routes.length === 1 ? routes[0] : routes.find(m => m.default_for_project);
    if (route) return leaseFiles(route.resource_ref);
  } catch { /* The ledger or mapping itself can be unavailable. */ }
  return leaseFiles(project);
}

export async function legacyQueueCall(request: object) {
  const child = promisify(execFile)(process.env.HERDER_RESOURCE_BRIDGE_BIN || "herder_resource_bridge",
    ["--advisory-queue"], { timeout: 5000, killSignal: "SIGKILL", maxBuffer: 1024 * 1024 });
  child.child.stdin?.on("error", () => {});
  child.child.stdin?.end(JSON.stringify(request));
  const { stdout } = await child;
  return JSON.parse(stdout) as {
    queue_id?: string; status?: string; lease?: string; position?: number; expires_at?: number;
    holder?: { session_id: string; expires_at: number } | null; files: ReturnType<typeof leaseFiles>;
  };
}
