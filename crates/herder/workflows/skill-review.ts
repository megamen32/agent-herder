// Weekly, owner-controlled review of skills opened in agent chats.
// The Rust adapter is the read-only counter (`herder-http --skill-review DAYS`), found beside the
// running herder-http/worker release. This workflow never changes a skill until the owner answers its question.
export const on = { cron: "0 7 * * 0" }; // 10:00 Moscow, shipped disabled by the workflow automation page.

const DAY = 86_400_000;
const topic = "agent-herder", me = "skill-review";
const choices = ["Сделать всё предложенное", "Посмотрю сам на странице «Скиллы»", "Не сейчас"] as const;

export type Proposal = {
  id: string; skills: string[]; do: "off" | "project"; project: string | null;
  chats: number; lastUsedMs: number; reason: string;
};
export type Report = { window: { from: number; to: number }; read: unknown; proposals: Proposal[]; kept: unknown[] };
export type AnswerDecision = { action: "apply" } | { action: "keep"; days: number } | { action: "wait" };
export type Question = { id: string; text: string; options: readonly string[] };

// Pure UTC date conversion; workflow sandboxes do not expose Date.
function iso(ms: number) {
  const days = Math.floor(ms / DAY), z = days + 719468, era = Math.floor(z / 146097), doe = z - era * 146097;
  const yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365);
  const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100)), mp = Math.floor((5 * doy + 2) / 153);
  const year = yoe + era * 400 + (mp < 10 ? 0 : 1), month = mp < 10 ? mp + 3 : mp - 9;
  const day = doy - Math.floor((153 * mp + 2) / 5) + 1;
  return `${String(year).padStart(4, "0")}-${String(month).padStart(2, "0")}-${String(day).padStart(2, "0")}`;
}
const moscowDay = (ms: number) => iso(ms + 3 * 3600000);

export function newProposals(proposals: Proposal[], seen: Record<string, unknown>): Proposal[] {
  return proposals.filter(one => !Object.prototype.hasOwnProperty.call(seen, one.id));
}

export function question(date: string, proposals: Proposal[]): Question {
  return {
    id: `skill-review-${date}`,
    text: `Нашёл ${proposals.length} предложение${proposals.length === 1 ? "" : "я"} по скиллам: выключить или ограничить их проектом?`,
    options: choices,
  };
}

export function answerDecision(answer: unknown): AnswerDecision {
  const text = typeof answer === "string" ? answer.trim() : "";
  if (text === choices[0]) return { action: "apply" };
  if (text === choices[1] || text === choices[2]) return { action: "keep", days: 30 };
  return { action: "wait" };
}

const json = (value: unknown) => typeof value === "string" ? JSON.parse(value) : value;

async function readReport(days: number, request: unknown): Promise<Report> {
  const script = `set -eu
bin="${'${HERDER_HTTP:-}'}"
if [ -z "$bin" ]; then bin="$(command -v herder-http || true)"; fi
if [ -z "$bin" ]; then
  worker="$(command -v herder_process_worker || true)"
  [ -n "$worker" ] && bin="$(dirname "$(readlink -f "$worker")")/herder-http"
fi
[ -x "$bin" ] || { echo "herder-http not found beside the running worker" >&2; exit 127; }
exec "$bin" --skill-review "$1"`;
  const result = await exec({ argv: ["bash", "-c", script, "skill-review", String(days)], stdin: JSON.stringify(request), timeoutMs: 120000 });
  if (result.exitCode !== 0 || !result.stdout.trim()) throw Error(`skill review failed: ${result.stderr?.trim() || `exit ${result.exitCode}`}`);
  return json(result.stdout) as Report;
}

function rows(value: any, key: string): any[] {
  const result = json(value);
  return Array.isArray(result?.[key]) ? result[key] : [];
}

export function answerFromTasks(tasks: any[], id: string): string | undefined {
  const row = tasks.find(one => one?.id === id);
  const answer = row?.answer ?? row?.answered?.answer ?? row?.question?.answer ?? row?.resolution;
  return typeof answer === "string" ? answer : typeof answer?.text === "string" ? answer.text : undefined;
}

async function applyProposals(proposals: Proposal[]): Promise<string[]> {
  const failed: string[] = [];
  for (const proposal of proposals) {
    const change = proposal.do === "off"
      ? { change: "disable", kind: "skill", name: proposal.skills[0] }
      : { change: "project_only", kind: "skill", name: proposal.skills[0], project: proposal.project };
    try {
      await herder("extension_set", { ...change, proposal_id: proposal.id });
    } catch (error) {
      failed.push(`${proposal.id}: ${String((error as Error)?.message ?? error).slice(0, 300)}`);
    }
  }
  return failed;
}

export default async function main(args: { days?: number; manual?: boolean } = {}) {
  const nowMs = await now();
  const days = Math.max(1, Math.min(3650, Math.floor(args.days ?? 35)));
  const stored: any = await state.get("review") ?? { seen: {}, kept: {} };
  const kept = Object.fromEntries(Object.entries<number>(stored.kept ?? {}).filter(([, until]) => until > nowMs));
  const listing = await herder("extension_list", {});
  const projects = await herder("discover_projects", {});
  const skills = rows(listing, "skills").length ? rows(listing, "skills") : rows(listing, "extensions");
  const projectRows = rows(projects, "projects");
  const report = await readReport(days, {
    now: nowMs,
    skills: skills.map((skill: any) => ({ name: skill.name, harness: skill.harness, description: skill.description, source: skill.source, pack: skill.pack, enabled: skill.enabled })),
    projects: projectRows.map((project: any) => ({ name: project.name, folder: project.folder })),
    kept,
  });
  await state.set("last", report);
  const fresh = newProposals(report.proposals ?? [], stored.seen ?? {});
  if (!fresh.length) return { report, proposals: [], waiting: false };
  const date = moscowDay(nowMs), q = question(date, fresh);
  const goalRows = rows(await herder("goal_list", { topic, all: true }), "tasks");
  const existingAnswer = answerFromTasks(goalRows, q.id);
  if (!existingAnswer && !args.manual) {
    await herder("goal_set", {
      topic, me, id: q.id, state: "open", size: "M", gain: "owner", text: q.text,
      title: `Лишние скиллы: ${fresh.length} предложений`, question: { text: q.text, options: q.options },
      check: "Владелец выбрал действие или item закрыт после 7 дней.",
    });
    return { report, proposals: fresh, question: q, waiting: true };
  }
  if (args.manual && !existingAnswer) return { report, proposals: fresh, question: q, waiting: false };
  const decision = answerDecision(existingAnswer);
  if (decision.action === "wait") return { report, proposals: fresh, question: q, waiting: true };
  const seen = { ...(stored.seen ?? {}), ...Object.fromEntries(fresh.map(one => [one.id, date])) };
  if (decision.action === "keep") {
    const until = nowMs + decision.days * DAY;
    const nextKept = { ...kept, ...Object.fromEntries(fresh.flatMap(one => one.skills.map(skill => [skill, until]))) };
    await state.set("review", { seen, kept: nextKept });
    await herder("goal_set", { topic, me, id: q.id, state: "done", note: `Владелец отложил предложения на ${decision.days} дней.` });
    return { report, proposals: fresh, decision, waiting: false };
  }
  const failed = await applyProposals(fresh);
  await state.set("review", { seen, kept });
  await herder("goal_set", { topic, me, id: q.id, state: "done", note: failed.length ? `Применено не всё. Ошибки: ${failed.join("; ")}` : "Все предложения применены." });
  return { report, proposals: fresh, decision, failed, waiting: false };
}
