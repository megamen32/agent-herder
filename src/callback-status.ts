import { execFile } from "node:child_process";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

type Attempt = { attempt: number; started_at: number; finished_at?: number; outcome: string; error?: string | null };
type Row = { setting_key: string; value_json: string; updated_at: string };

async function databasePaths(): Promise<string[]> {
  const paths = new Set<string>(["/home/roomhacker/herder-artifacts/installed-v1/herder-owner-home/authority/state.db"]);
  try {
    const { stdout } = await execFileAsync("ps", ["-eo", "args="], { maxBuffer: 2 * 1024 * 1024 });
    for (const match of stdout.matchAll(/--trusted-owner-profile\s+(\S+)/g)) {
      const profile = match[1];
      const authority = profile.slice(0, profile.lastIndexOf("/authority/profile-"));
      if (authority) paths.add(`${authority}/authority/state.db`);
    }
  } catch { /* the canonical local path remains available */ }
  return [...paths];
}

async function readRows(path: string): Promise<Row[]> {
  try {
    const { stdout } = await execFileAsync("sqlite3", ["-json", path,
      "select setting_key,value_json,updated_at from settings where scope='completion-outbox-v1' order by updated_at desc limit 500;"],
      { maxBuffer: 16 * 1024 * 1024 });
    return JSON.parse(stdout || "[]") as Row[];
  } catch { return []; }
}

export async function callbackStatus(args: { sessionId?: string; jobId?: string; turnId?: string; inputId?: string; recent?: number }) {
  const wanted = [args.sessionId, args.jobId, args.turnId, args.inputId].filter(Boolean) as string[];
  const records = (await Promise.all((await databasePaths()).map(readRows))).flat();
  const seen = new Set<string>();
  const callbacks = records.flatMap(row => {
    if (seen.has(row.setting_key)) return [];
    seen.add(row.setting_key);
    let value: any;
    try { value = JSON.parse(row.value_json); } catch { return []; }
    const item = value?.item;
    const parent = typeof item?.parent === "string" ? item.parent : "";
    const sessionId = parent.startsWith("claude-web:") ? parent.slice("claude-web:".length) : parent;
    const turnId = item?.event_id;
    const requestKey = item?.request_key ?? row.setting_key;
    if (wanted.length && !wanted.some(key => [sessionId, turnId, requestKey, value?.job_id].includes(key))) return [];
    const attempts: Attempt[] = Array.isArray(value?.attempt_log) ? value.attempt_log.map((attempt: Attempt) => ({
      attempt: attempt.attempt, started_at: attempt.started_at, ...(attempt.finished_at === undefined ? {} : { finished_at: attempt.finished_at }),
      outcome: attempt.outcome, ...(attempt.error ? { error: attempt.error } : {}),
    })) : [];
    const state = value?.finished ? "delivered" : attempts.at(-1)?.outcome === "retrying" ? "retrying" : attempts.at(-1)?.outcome === "failed" ? "failed" : "pending";
    return [{ sessionId, turnId, requestKey, attempts, lastError: attempts.at(-1)?.error ?? null, state, updatedAt: Number(row.updated_at) || null }];
  });
  return { callbacks: callbacks.slice(0, Math.min(args.recent ?? 20, 100)) };
}
