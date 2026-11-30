import type {HarnessAdapter} from "../types/index.js";
import type {SessionSupervisor} from "../session-supervisor.js";

/** Refresh the same supervisor snapshot that the list serves. */
export async function rescanChats(adapters: Map<string,HarnessAdapter>, supervisor: Pick<SessionSupervisor,"listSessionsFast"|"refreshSessions"|"nativeInventorySnapshot">) {
  const harnesses = new Set([...adapters.keys(), ...supervisor.listSessionsFast().sessions.map(row=>row.harness)]);
  const failed = new Set<string>();
  await Promise.all([...adapters].map(async ([harness,adapter]) => {
    const scanner = adapter as HarnessAdapter & {fullScan?:()=>Promise<unknown>};
    try { await scanner.fullScan?.(); } catch { failed.add(harness); }
  }));
  await supervisor.refreshSessions();
  const {failures,sources}=supervisor.nativeInventorySnapshot();
  return [...harnesses].map(harness=>({
    harness, status: !adapters.has(harness) ? "skipped:unknown"
      : failed.has(harness) || failures[harness] || !sources[harness] ? "error" : "ok"
  }));
}
