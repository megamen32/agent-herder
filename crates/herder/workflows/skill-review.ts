// Saved-workflow I/O shim. Review decisions, snapshots and receipt checks live in Rust.
// State `destination` names the local skill instance and its existing Herder MCP target.
export const on = { cron: "0 7 * * 0", enabled: false }; // Sunday 10:00 Moscow.
const topic = "agent-herder", me = "skill-review";
const again = { onCut: "repeat" as const };
const day = 86_400_000, poll = 600_000, days = 35;
const toolValue = (value: any) => typeof value === "string" ? JSON.parse(value) : value;

export function nextSleep(at: number, deadline: number) {
  return Math.max(0, Math.min(poll, deadline - at));
}

async function adapter(flags: string[], input: unknown) {
  const script = `set -eu
export HOME=~
bin=
pid=$PPID
while [ "$pid" -gt 1 ]; do
  exe="$(readlink "/proc/$pid/exe" 2>/dev/null || true)"
  case "$exe" in
    */herder_process_worker|*/herder-http) bin="$(dirname "$exe")/herder-http"; break;;
  esac
  pid="$(ps -o ppid= -p "$pid" | tr -d ' ')"
  pid="${'${pid:-1}'}"
done
if [ -z "$bin" ]; then
  worker="$(command -v herder_process_worker || true)"
  if [ -n "$worker" ]; then bin="$(dirname "$(readlink -f "$worker")")/herder-http"; fi
fi
[ -x "$bin" ] || { echo "herder-http not found beside the running worker" >&2; exit 127; }
exec "$bin" "$@"`;
  const result = await exec({
    argv: ["bash", "-c", script, "skill-review", ...flags], stdin: JSON.stringify(input),
    timeoutMs: 120000, ...again,
  });
  if (result.exitCode !== 0 || result.truncated) {
    throw Error(`Не удалось запустить обзор скиллов: ${result.stderr.trim() || `код ${result.exitCode}`}`);
  }
  return JSON.parse(result.stdout);
}

const planStep = (input: unknown) => adapter(["--skill-review-step"], input);
const goal = (args: object) => herder("goal_set", { topic, me, ...args });

async function readTask(id: string) {
  try {
    const found = await herder("goal_list", { topic, id }, {
      select: { item: { id: true, state: true, at: true, answered: { answer: true, text: true } } },
    });
    if (found?.item?.id !== id) return undefined;
    return found.item;
  } catch (error) {
    if (String(error).includes("goal_list was refused: task_not_found")) return null;
    return undefined;
  }
}

async function scan(at: number, instance_ref: unknown, kept: unknown) {
  const failed: string[] = [];
  let listing, projects;
  if (typeof instance_ref !== "string" || !instance_ref.trim()) {
    failed.push("Настройки обзора: не указан экземпляр со скиллами");
  } else {
    try {
      listing = await herder("extension_list", { instance_ref, kind: "skill" });
      if (listing?.instance_ref !== instance_ref || listing?.support?.skill?.supported !== true ||
          !Array.isArray(listing?.extensions)) throw Error("Нет списка скиллов");
    } catch { failed.push("Список скиллов"); }
    try {
      projects = await herder("discover_instances", { kind: "projects", instance_ref });
      if (!Array.isArray(projects?.projects)) throw Error("Нет списка проектов");
    } catch { failed.push("Список проектов"); }
  }
  if (!failed.length) {
    try {
      const report = await adapter(["--skill-review", String(days)], { now: at, kept, instance_ref, listing, projects });
      return { ...report, time: at, failed: report.read.failed };
    } catch { failed.push("Подсчёт по чатам"); }
  }
  return { time: at, window: { from: at - days * day, to: at }, proposals: [], failed };
}

async function resolveReview(stored: any, deadline: number, save: (value: any) => Promise<void>) {
  const { id } = stored.pending;
  let previousAnswer;
  for (;;) {
    const task = await readTask(id);
    const at = await now();
    const remaining = nextSleep(at, deadline);
    if (task?.state === "done" || task?.state === "cancelled") {
      const result = await planStep({ step: "expire", stored, now: at });
      await save({ ...result.stored, pending: null });
      return { id, waiting: false };
    }
    let note = stored.pending.note;
    let failed = [];
    if (!note) {
      if ((task === null && remaining) || (task?.answered && JSON.stringify(task.answered) !== previousAnswer)) {
        previousAnswer = JSON.stringify(task?.answered);
        const plan = await planStep({ step: "resume", now: at, stored, task });
        if (plan.action === "ask") {
          const receipt = await goal(plan.question);
          if ((receipt?.task ?? receipt?.item)?.id !== id) throw Error(`Вопрос не подтверждён: ${id}`);
        } else if (plan.action === "apply" || plan.action === "keep" || plan.action === "later") {
          const receipts = [];
          // On replay, a switch with changed:false confirms the same desired state.
          for (const call of plan.mutations ?? []) {
            try {
              receipts.push(toolValue(await mcp(call.target, call.tool, call.args, again)));
            } catch {
              receipts.push({ error: "Нет подтверждения переключения" });
            }
          }
          const result = await planStep({ step: "finish", now: at, stored, task, receipts });
          stored = result.stored;
          note = result.note;
          failed = result.failed;
          await save(stored);
        }
      }
      if (!note && !remaining) {
        const result = await planStep({ step: "expire", stored, now: at });
        stored = result.stored;
        note = result.note;
        await save(stored);
      }
    }
    if (note) {
      if (task !== null) {
        const receipt = await goal({ id, state: "done", note });
        if ((receipt?.task ?? receipt?.item)?.state !== "done") throw Error(`Закрытие не подтверждено: ${id}`);
      }
      await save({ ...stored, pending: null });
      return { id, failed, waiting: false };
    }
    await sleep(remaining);
  }
}

export default async function main(args: {
  source?: string; event?: string; automation_ref?: string; payload?: { scheduled_at_ms?: number };
  target?: string; instance_ref?: string;
} = {}) {
  let entries = await state.list();
  let entry = entries.find(item => item.key === "review");
  let stored = entry?.value ?? {};
  let revision = entry?.revision ?? 0;
  async function save(value: any) {
    revision = (await state.set("review", value, { expectedRevision: revision })).revision;
  }
  const slot = args.source === "cron" && args.event === "schedule" &&
    typeof args.automation_ref === "string" ? args.payload?.scheduled_at_ms : undefined;
  if (typeof slot === "number" && stored.pending) {
    // Older releases stored the epoch time as the item ID suffix.
    const deadline = stored.pending.deadline ?? Number(stored.pending.id.slice("skill-review-".length)) + 7 * day;
    const finished = await resolveReview(stored, deadline, save);
    if (slot < deadline) return finished; // Same occurrence, after recovery.
    // The following Sunday also scans if it inherited last week's unresolved question.
    entries = await state.list();
    entry = entries.find(item => item.key === "review");
    stored = entry?.value ?? {};
    revision = entry?.revision ?? 0;
    if (stored.pending) return finished;
  }
  const at = await now();
  const configured = entries.find(item => item.key === "destination")?.value;
  const target = args.target ?? configured?.target;
  const instance_ref = args.instance_ref ?? configured?.instance_ref;
  const report = await scan(at, instance_ref, stored.kept ?? {});
  await state.set("last", report);
  // A page run is read-only, even when a scheduled question is already open.
  if (typeof slot !== "number" || !report.proposals.length) return report;
  if (typeof target !== "string" || !target.trim()) {
    const last = { ...report, failed: [...report.failed, "Настройки обзора: не указан адрес Herder"] };
    await state.set("last", last);
    return last;
  }
  const plan = await planStep({
    step: "prepare", now: at, slot, stored, destination: { target, instance_ref }, proposals: report.proposals,
  });
  if (!plan.question) return report;
  // Save the question and its exact proposal snapshot before creating the shared item.
  await save(plan.stored);
  return resolveReview(plan.stored, plan.stored.pending.deadline, save);
}
