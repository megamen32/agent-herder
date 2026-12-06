// Sessions of this instance that have been running without activity for too long or ended without an
// answer. It reads herder's own registry through the host process, with the caller's rights.
// args: { instance_ref?: string; parent?: string; stalled_minutes?: number; limit?: number }
//   parent           nativeSessionId of the sending lead: only its sessions are checked. The run
//                    fails with the reason while herder does not know this filter.
//   stalled_minutes  how long a running session may stay silent (default 30).
//   limit            how many of the most recently active sessions to check (default 100).
type SessionRow = {
  session_ref: string;
  lastActivity?: number | null;
  title?: string | null;
  model?: string | null;
};
type SessionStatus = {
  status?: string | null;
  lastActivityAt?: number | null;
  finishedAt?: number | null;
  assistant?: string | null;
  failure?: unknown;
};
type StalledSession = {
  session_ref: string;
  title: string | null;
  model: string | null;
  status: string | null;
  reason: "running_without_activity" | "ended_without_answer";
  idle_minutes: number;
  failure: unknown;
};
// A session counts as ended only in these states; a session that was created and never started
// does not.
const ENDED = new Set(["completed", "failed", "errored", "error", "interrupted", "cancelled"]);

export default async function main(
  args: { instance_ref?: string; parent?: string; stalled_minutes?: number; limit?: number } = {},
) {
  const stalledMinutes = args.stalled_minutes ?? 30;
  const nowMs = await now();
  const listing: { sessions?: SessionRow[]; complete?: boolean | null } = await herder("sessions", {
    action: "list",
    instance_ref: args.instance_ref,
    parent: args.parent,
  });
  const rows = (listing.sessions ?? [])
    .slice()
    .sort((left, right) => (right.lastActivity ?? 0) - (left.lastActivity ?? 0))
    .slice(0, args.limit ?? 100);
  const stalled: StalledSession[] = [];
  const unreadable: Array<{ session_ref: string; error: string }> = [];
  for (const row of rows) {
    let status: SessionStatus;
    try {
      status = await herder("session", { action: "status", session_ref: row.session_ref });
    } catch (error) {
      // One closed or foreign session must not hide the rest of the report.
      unreadable.push({ session_ref: row.session_ref, error: String(error) });
      continue;
    }
    const lastActivity = status.lastActivityAt ?? row.lastActivity ?? 0;
    const runningTooLong =
      status.status === "running" && nowMs - lastActivity > stalledMinutes * 60000;
    const endedWithoutAnswer =
      ENDED.has(status.status ?? "") && (status.failure != null || !status.assistant);
    if (!runningTooLong && !endedWithoutAnswer) continue;
    stalled.push({
      session_ref: row.session_ref,
      title: row.title ?? null,
      model: row.model ?? null,
      status: status.status ?? null,
      reason: runningTooLong ? "running_without_activity" : "ended_without_answer",
      idle_minutes: Math.max(0, Math.floor((nowMs - lastActivity) / 60000)),
      failure: status.failure ?? null,
    });
  }
  return {
    generated_at: nowMs,
    checked: rows.length,
    complete: listing.complete ?? null,
    stalled,
    unreadable,
    summary: stalled.map(
      (session) => session.session_ref + " " + session.reason + " " + session.idle_minutes + " min",
    ),
  };
}
