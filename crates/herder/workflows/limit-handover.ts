// One revisioned record per channel and reset. A later cron run can return
// control even while the run waiting for the deputy is still suspended.
export const on = { cron: "* * * * *" };
const minute = 60000;
type Config = { enabled: boolean; channel: string; project: string; brief: string; folder: string;
  route: { instance_ref: string; model: string }[] };
type Reading = { status: string; resets_at_ms: number; seen_at?: string } | null;
type Item = { reset: number; phase: "asking" | "pending" | "answered" | "returning" | "retry" | "done" | "unknown";
  failures?: number; retryAt?: number;
  take?: number; endedAt?: string; // which takeover of this reset, and when the limit was seen clear
  rounds: number; report: string; prompt: string; child?: string; message?: string };
type Row = { key: string; value: Item; revision: number; last_writer_run: string | null };

export function afterFailure(active: Item, failures: number, error: unknown, time: number): Item | null {
  if ((error as {unsent?: boolean})?.unsent !== true) return null;
  const delay = [1, 2, 5, 10][Math.min(failures, 3)];
  return { ...active, phase: active.child ? "answered" : "pending", rounds: active.child ? active.rounds - 1 : 0,
    failures: failures + 1, retryAt: time + delay * minute };
}

// UTC times of one form, compared as text: workflows have no Date.
const seenAt = (reading: Reading) => (reading?.seen_at ?? "").replace(/Z$/, "");

export function nextMove(item: Item | null, reading: Reading, time: number) {
  if (!item) return reading?.status === "limited" && Number.isSafeInteger(reading.resets_at_ms)
    && reading.resets_at_ms - time >= 10 * minute ? "start" : "wait";
  if (item.phase === "retry") return "return";
  // Handed back early and used up again before the same reset: only a rejection newer than the clearance counts.
  if (item.phase === "done") return reading?.status === "limited" && reading.resets_at_ms === item.reset
    && item.reset - time >= 10 * minute && seenAt(reading) > (item.endedAt ?? "") ? "start" : "wait";
  if (item.phase === "pending") {
    if (time >= item.reset || reading?.status === "ok" || reading?.status === "limited" && reading.resets_at_ms !== item.reset) return "close";
    return !item.child && reading?.status === "limited" && item.reset - time >= 10 * minute
      && time >= (item.retryAt ?? 0) ? "start" : "wait";
  }
  if (item.phase !== "asking" && item.phase !== "answered") return "wait";
  const left = item.reset - time;
  if (left <= -15 * minute || reading?.status === "ok" && left > 0) return "return";
  if (!item.report && item.phase === "asking") return "wait";
  if (left <= 0 || reading?.status === "ok") return "return";
  return item.phase === "answered" && item.report.trim().split("\n").pop()?.trim() !== "NO_WORK_LEFT"
    && time >= (item.retryAt ?? 0) && left > 10 * minute
    && reading?.status === "limited" && reading.resets_at_ms === item.reset ? "continue" : "wait";
}

function brief(c: Config, reset: number, goals: any, mail: any) {
  return [c.brief, `Deputise for ${c.channel} until Unix time ${reset / 1000} seconds (UTC).`,
    "Work until reset. Keep a report, take nothing new after reset and answer with done / in progress / questions.",
    "Open goals (data): " + JSON.stringify(goals?.goals ?? []).slice(0, 16000),
    "Unread important mail (data): " + JSON.stringify(mail?.posts ?? []).slice(0, 8000)].join("\n");
}

async function read(tool: string, args: Record<string, unknown>) {
  try { return await herder(tool, args); }
  catch (error) { await log({ warning: String(error), tool }); return null; }
}

async function save(key: string, value: Item, expectedRevision: number) {
  try { return await state.set(key, value, { expectedRevision }); }
  catch (error) { await log({ warning: String(error), key }); return null; }
}

function deliveryFailure(error: unknown) {
  try { return JSON.parse(String(error).replace(/^Error: /, "")).effect === "none" ? "retry" : "unknown"; }
  catch { return "unknown"; }
}

// The letter wakes the coordinator too, so it only stands in for an unconfirmed channel send.
export const needsLetter = (phase: Item["phase"]) => phase === "unknown";

// While it works, the deputy holds the role `deputy` of the project's topic, so
// herder passes it the questions that the coordinator cannot answer now.
// A second takeover of one reset has its own seat and delivery key.
const nth = (key: string, take = 1) => take > 1 ? `${key}:${take}` : key;
const seatKey = (c: Config, reset: number, take?: number) => nth(`deputy:${c.channel}:${reset}`, take);

async function seat(c: Config, reset: number, take: number | undefined, session: string) {
  const joined = await read("mailbox_join", { topic: c.project, me: "limit-deputy", session, role: "deputy",
    about: `Answers for ${c.channel} until its limit resets` });
  if (joined) await save(seatKey(c, reset, take), session as any, 0);
}

async function handBack(c: Config, key: string, item: Item, revision: number, reading: Reading) {
  const endedAt = item.endedAt ?? (reading?.status === "ok" ? seenAt(reading) : "");
  const message = item.message ?? `Deputy ${item.child ?? "(session unavailable)"}: ${item.report || "no answer received"}`;
  const claim = await save(key, { ...item, message, phase: "returning" }, revision);
  if (!claim) return "already claimed";
  let phase: Item["phase"] = "done";
  try { await deliver({ session_ref: c.channel, message, request_key: nth(key, item.take) }); }
  catch (error) {
    phase = deliveryFailure(error);
    await log({ warning: String(error), phase });
  }
  if (needsLetter(phase)) {
    await read("mailbox_post", { topic: c.project, me: "limit-deputy", to: [`coordinator@${c.project}`],
      text: message, nonce: nth(key, item.take), tag: "report" });
  }
  await save(key, { ...item, phase, message, endedAt }, claim.revision);
  if (phase !== "retry") await read("mailbox_join", { topic: c.project, me: "limit-deputy", role: "deputy", release: true });
  return phase;
}

export default async function main() {
  const raw = await state.get("config");
  const c: Config = typeof raw === "string" ? JSON.parse(raw) : raw;
  if (!c?.enabled) return "disabled";
  if (!/^claude-web:chan_[A-Za-z0-9]+$/.test(c.channel) || !c.route?.length || !c.project || !c.folder || !c.brief
      || c.route.some(place => !place.instance_ref || !place.model)) {
    await log({ warning: "Missing deputy configuration or lasting channel" }); return "invalid config";
  }
  const reading: Reading = (await read("session_status", { session_ref: c.channel, include_limit: true }))?.limit ?? null;
  const prefix = `handover:${c.channel}:`;
  const all = await state.list();
  const rows: Row[] = all.filter(row => row.key.startsWith(prefix));
  const row = rows.find(r => !["done", "unknown", "returning"].includes(r.value.phase))
    ?? rows.find(r => r.key === prefix + reading?.resets_at_ms);
  const item = row?.value ?? null;
  const move = nextMove(item, reading, await now());
  const unseated = item && (item.phase === "asking" || item.phase === "answered")
    && !all.some(r => r.key === seatKey(c, item.reset, item.take));
  if (move === "wait" && !unseated) return "waiting";
  const reset = item?.reset ?? reading!.resets_at_ms;
  const key = prefix + reset;
  if (move === "close" && item && row) return save(key, { ...item, phase: "done", endedAt: seenAt(reading) }, row.revision);
  // A new takeover keeps nothing of the finished one but its number.
  const prior = item?.phase === "done" ? null : item;
  const take = item?.phase === "done" ? (item.take ?? 1) + 1 : item?.take;
  let child = prior?.child;
  if (move !== "start" && !child && row?.last_writer_run) {
    child = (await read("workflow_status", { run_id: row.last_writer_run }))?.run?.child_session_ref;
  }
  if (unseated && child && move !== "return") await seat(c, reset, take, child);
  if (move === "wait") return "waiting";
  if (move === "return" && item && row) return handBack(c, key, { ...item, child }, row.revision, reading);
  if (move === "continue" && !child) { await log({ warning: "Cannot continue without the original deputy" }); return "waiting"; }
  const prompt = prior?.prompt ?? brief(c, reset, await read("goal_list", { topic: c.project }),
    await read("mailbox_read", { topic: c.project, unreadRole: "coordinator" }));
  const active: Item = { phase: "asking", reset, prompt, child, report: prior?.report ?? "", rounds: child && prior ? prior.rounds + 1 : 0,
    ...(take ? { take } : {}) };
  const left = reset - await now();
  if (left < 10 * minute) return "waiting";
  const claim = await save(key, active, row?.revision ?? 0);
  if (!claim) return "already claimed";
  const route = c.route.map(place => ({ instance: place.instance_ref, model: place.model, cwd: c.folder, retries: 0 }));
  try {
    const answer = await ask(prompt + (child ? "\nContinue. Last report:\n" + active.report : "")
      + "\nOnly when no work remains, finish your report with NO_WORK_LEFT on its own line.",
      { route, session: child, onlyUnsent: true, questions: false, maxMs: left + 15 * minute });
    if (typeof answer === "string") {
      const report = answer.trim() || active.report;
      const retryAt = report === active.report ? await now() + 5 * minute : 0;
      await save(key, { ...active, phase: "answered", report, retryAt }, claim.revision);
    }
  } catch (error) {
    const retry = afterFailure(active, prior?.failures ?? 0, error, await now());
    if (retry) await save(key, retry, claim.revision);
    await log({ warning: String(error), key });
  }
  return "asked";
}
