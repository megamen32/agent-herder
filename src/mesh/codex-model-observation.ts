import { constants } from "node:fs";
import { open, realpath } from "node:fs/promises";
import { join, sep } from "node:path";

export type ModelTurn = {
  at: string;
  outcome: "answered" | "model_unavailable" | "quota_exhausted" | "failed";
  httpStatus?: number;
};

/** Only report completed turns bound to this model by the native turn id. */
export function lastModelTurn(lines: string, model: string): ModelTurn | undefined {
  const turns = new Set<string>();
  let last: ModelTurn | undefined;
  for (const line of lines.split("\n")) {
    let row;
    try { row = JSON.parse(line); } catch { continue; }
    const p = row?.payload;
    if (typeof p?.turn_id !== "string") continue;
    if (row.type === "turn_context" && p.model === model) turns.add(p.turn_id);
    if (row.type !== "event_msg" || p.type !== "task_complete" || !turns.has(p.turn_id)) continue;
    const time = typeof row.timestamp === "string" ? Date.parse(row.timestamp) : NaN;
    if (!Number.isFinite(time)) continue;
    const at = new Date(time).toISOString();
    if (last && last.at >= at) continue;
    if (p.error) {
      const message = typeof p.error.message === "string" ? p.error.message : "";
      const status = /unexpected status (\d{3})\b/i.exec(message);
      const httpStatus = status ? Number(status[1]) : undefined;
      const outcome = httpStatus === 503 && /unavailable/i.test(message) ? "model_unavailable"
        : /insufficient_quota|quota (?:exhausted|exceeded)|usage limit reached/i.test(message) ? "quota_exhausted" : "failed";
      last = { at, outcome, httpStatus };
    } else if (typeof p.last_agent_message === "string" && p.last_agent_message.trim()) {
      last = { at, outcome: "answered" };
    }
  }
  return last;
}

export async function observedModel(home: string, provider: string, model: string) {
  let latest: ModelTurn | undefined;
  try {
    const { DatabaseSync } = await import("node:sqlite");
    const db = new DatabaseSync(join(home, "state_5.sqlite"), {readOnly: true});
    let rows;
    try {
      rows = db.prepare("SELECT rollout_path FROM threads WHERE model = ? AND model_provider = ? ORDER BY updated_at DESC LIMIT 4").all(model, provider);
    } finally { db.close(); }
    const base = await realpath(home);
    for (const row of rows) {
      if (typeof row.rollout_path !== "string") continue;
      const path = await realpath(row.rollout_path).catch(() => "");
      if (!path.endsWith(".jsonl") || !["sessions","archived_sessions"].some(dir => path.startsWith(join(base,dir) + sep))) continue;
      const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW).catch(() => undefined);
      if (!file) continue;
      try {
        const stat = await file.stat();
        if (!stat.isFile()) continue;
        const size = Math.min(stat.size, 512 * 1024);
        const buffer = Buffer.alloc(size);
        const {bytesRead} = await file.read(buffer, 0, size, stat.size - size);
        const turn = lastModelTurn(buffer.toString("utf8", 0, bytesRead), model);
        if (turn && (!latest || latest.at < turn.at)) latest = turn;
      } finally { await file.close(); }
    }
  } catch { /* Missing or incompatible native state yields unknown availability. */ }
  return {model, lastObserved: latest ?? null};
}
