// Which skills nobody needs and which only one project uses. `herder-http --skill-review` counts from the chats; the owner decides.
// Save as skill-review on opencode-noticeplace-local. Needs trusted exec. Sunday 10:00 Moscow (07:00 UTC), shipped switched off:
// the page switches it with /api/workflow-automations. A run from the page or by hand asks nothing, it only refreshes the page.
export const on = { cron: "0 7 * * 0", enabled: false };

const topic = "agent-herder", me = "skill-review", owner = "opencode-noticeplace-local", target = "mcp:shell:server-100:agent-herder";
const day = 86400000, days = 35, every = 10 * 60000, waitFor = 7 * day, quietFor = 30 * day;
export const options = ["Сделать всё предложенное", "Посмотрю сам на странице «Скиллы»", "Не сейчас"];

export type Proposal = { id: string; skills: string[]; do: "off" | "project"; project: string | null; chats: number; lastUsedMs: number; reason: string };
export type Pending = { id: string; proposals: Proposal[]; until: number; instances: string[]; outcomes: Outcome[] };
export type Outcome = { skills: string[]; do: Proposal["do"]; project: string | null; done: string[]; same: string[]; failed: [string, string][] };

// The sandbox has no Date: the Moscow calendar day of an epoch ms (civil-from-days).
export function moscowDay(ms: number) {
  const days = Math.floor((ms + 10800000) / day) + 719468, era = Math.floor(days / 146097), doe = days - era * 146097;
  const yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365);
  const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100)), mp = Math.floor((5 * doy + 2) / 153);
  const month = mp < 10 ? mp + 3 : mp - 9, year = yoe + era * 400 + (month <= 2 ? 1 : 0);
  return `${String(year).padStart(4, "0")}-${String(month).padStart(2, "0")}-${String(doy - Math.floor((153 * mp + 2) / 5) + 1).padStart(2, "0")}`;
}

const parsed = (value: any) => typeof value === "string" ? JSON.parse(value) : value;

// What a worker needs from an error, without addresses and keys.
export const reason = (e: any) => String(e?.message ?? e)
  .replace(/https?:\/\/\S+/g, '<url>').replace(/(bearer\s+|gptk_|(?:token|key|password|secret)[\w-]*[\\"']*\s*[=:]\s*[\\"']*)[^\s\\"']+/gi, '$1<cut>').slice(0, 300);

// Pure: the plugin a skill's folder belongs to, as the owner cabinet names it (`plugins/<pack>/skills/<name>`).
export function packOf(source: string | null | undefined) {
  const parts = (source ?? "").split("/").filter(Boolean), skills = parts.indexOf("skills"), plugins = parts.indexOf("plugins");
  if (skills < 1 || plugins < 0 || plugins > skills) return null;
  const before = parts[skills - 1];
  return /^\d/.test(before) ? (skills > 1 ? parts[skills - 2] : null) : before;
}

// Pure: the skills of one `extension_list` answer, as the counting takes them.
export function skillsOf(answer: any) {
  return (answer?.extensions ?? []).filter((row: any) => row.kind === "skill" && row.name).map((row: any) => ({
    name: row.name, harness: answer.harness ?? "", description: row.description ?? null, source: row.source ?? null,
    pack: packOf(row.source), enabled: row.status !== "disabled",
  }));
}

// Pure: the projects of a `discover_projects` answer, as the counting takes them.
export function projectsOf(answer: any) {
  return (answer?.projects ?? []).filter((row: any) => typeof row.project_ref === "string" && row.project_ref.startsWith("/"))
    .map((row: any) => ({ name: row.project_ref.replace(/\/+$/, "").split("/").pop(), folder: row.project_ref }));
}

// Pure: the instances whose chats the counting reads.
export function countedInstances(instances: any[]) {
  const node = instances.find(one => one.instance_ref === owner)?.node_ref;
  return node ? instances.filter(one => one.node_ref === node && ["opencode", "codex"].includes(one.harness)) : [];
}

// Pure: the kept skills nobody asks about again yet.
export const live = (kept: Record<string, number> | null, time: number) => Object.fromEntries(Object.entries(kept ?? {}).filter(([, until]) => until > time));

// Pure: what the owner has not been told about yet.
export const unseen = (proposals: Proposal[], seen: string[]) => proposals.filter(one => !seen.includes(one.id));

const plural = (n: number, one: string, few: string, many: string) => {
  const tail = Math.abs(n) % 100, last = tail % 10;
  return tail > 10 && tail < 20 || last > 4 || last === 0 ? many : last === 1 ? one : few;
};
const counted = (n: number, one: string, few: string, many: string) => `${n} ${plural(n, one, few, many)}`;

// Pure: what the owner reads in the list and in the question.
export const title = (proposals: Proposal[]) => `Лишние скиллы: ${counted(proposals.length, "предложение", "предложения", "предложений")}`;
export function questionText(proposals: Proposal[]) {
  const names = (action: Proposal["do"]) => proposals.filter(one => one.do === action).reduce((n, one) => n + one.skills.length, 0);
  const parts = [names("off") ? `выключить ${names("off")}` : "", names("project") ? `оставить только в одном проекте ${names("project")}` : ""].filter(Boolean);
  const all = proposals.reduce((n, one) => n + one.skills.length, 0);
  return `За ${days} дней нашлось ${counted(all, "лишний скилл", "лишних скилла", "лишних скиллов")}: ${parts.join(", ")} — сделать всё предложенное?`;
}
export const itemText = (proposals: Proposal[]) =>
  `Предложений: ${proposals.length}. Они на странице «Скиллы». Без ответа владельца ничего не переключаю.`;

// Trust the structured answer to this question, not an ordinary note.
export function answerOf(item: any) {
  const said = item?.answered?.answer;
  return item?.state !== "done" && typeof said === "string" ? said.trim() : "";
}
export const waiting = (item: any) => !answerOf(item) && item?.state !== "done" && !!item?.question;

// Pure: what one row of a switch receipt says. "none": that harness has no such skill.
export function receipt(row: any): "done" | "same" | "failed" | "none" {
  const code = row?.code ?? row?.error;
  if (code === "not_present") return "none";
  if (code || row?.effect === "pending" || row?.effect === "unknown" || row?.outcome === "not_confirmed") return "failed";
  return row?.changed === true ? "done" : row?.changed === false ? "same" : "failed";
}

// Pure: every targeted instance must account for every skill, even if it is absent there.
export function applied(proposal: Proposal, answer: any): Outcome {
  const instances: any[] = answer?.instances ?? [];
  const outcome: Outcome = { skills: proposal.skills, do: proposal.do, project: proposal.project, done: [], same: [], failed: [] };
  for (const name of proposal.skills) {
    const rows = instances.map(one => ({ instance: one.instance_ref, row: one.results?.find((row: any) => row.name === name), code: one.code, error: one.error }));
    const bad = rows.filter(one => one.error || receipt(one.row) === "failed");
    if (bad.length || !rows.length) {
      outcome.failed.push([name, bad.map(one => one.error ? reason(one.error) : one.instance ?? one.row?.code ?? one.code ?? "нет подтверждения").join(", ") || "нет подтверждения"]);
    }
    const changed = rows.some(one => receipt(one.row) === "done");
    if (changed) outcome.done.push(name);
    else if (rows.length && !bad.length) outcome.same.push(name);
  }
  return outcome;
}

// Pure: the note the item is closed with: what was done and what did not work, by name.
export function summary(outcomes: Outcome[]) {
  const names = (list: string[]) => list.join(", ");
  const lines = [
    `Выключены: ${names(outcomes.filter(one => one.do === "off").flatMap(one => one.done))}`,
    `Оставлены только в своём проекте: ${names(outcomes.filter(one => one.do === "project").flatMap(one => one.done.map(name => `${name} (${one.project?.split("/").pop()})`)))}`,
    `Уже так: ${names(outcomes.flatMap(one => one.same))}`,
    `Не получилось: ${names(outcomes.flatMap(one => one.failed.map(([name, why]) => `${name} (${why})`)))}`,
  ];
  return lines.filter(line => !line.endsWith(": ")).join("\n") || "Ничего не изменилось: всё уже было так.";
}

// The release binary next to the worker that runs this script; it reads the chats of $HOME itself. $2 is a stand for tests.
export const tool = String.raw`
export HOME=~
herder=$2
pid=$PPID
while [ -z "$herder" ] && [ "$pid" -gt 1 ]; do
  exe=$(readlink "/proc/$pid/exe" 2>/dev/null || ps -o comm= -p "$pid")
  case "$exe" in
    */herder-http|*/herder_process_worker) herder="$(dirname "$exe")/herder-http";;
  esac
  pid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')
  [ -n "$pid" ] || pid=1
done
[ -x "$herder" ] || { echo "herder-http next to the worker is not found" >&2; exit 1; }
exec "$herder" --skill-review "$1"
`;

async function count(request: unknown) {
  const r = await exec({ argv: ["bash", "-c", tool, me, String(days), ""], stdin: JSON.stringify(request), timeoutMs: 10 * 60000, onCut: "repeat" });
  if (r.exitCode !== 0 || r.timedOut || r.truncated) throw Error(`${r.truncated ? "answer too long" : `exit ${r.exitCode}`}: ${r.stderr.trim().split("\n").pop()}`);
  return JSON.parse(r.stdout);
}

// One herder read; a failure names its source and gives nothing.
async function read(name: string, args: unknown, failed: string[], label = "") {
  try { return parsed(await herder(name, args as { [key: string]: unknown })); }
  catch (error) { failed.push(`${name}${label ? ` ${label}` : ""}: ${reason(error)}`); return null; }
}

// A failed read is not proof that the question is absent.
async function item(id: string) {
  try {
    const found = parsed(await herder("goal_list", { topic, id }, { select: { item: { id: true, state: true, question: true, answered: { answer: true } } } }));
    if (found?.item?.id !== id) throw Error("Нет записи о вопросе");
    return found.item;
  } catch (error) {
    if (/was refused: task_not_found$/.test(reason(error))) return null;
    throw error;
  }
}

async function askOwner(asked: Pending) {
  try {
    const result = await herder("goal_set", { me, topic, id: asked.id, state: "open", gain: "owner",
      title: title(asked.proposals), text: itemText(asked.proposals), question: { text: questionText(asked.proposals), options } }, { onCut: "throw" });
    if (result?.task?.question) return;
  } catch (_) { /* A cut may have committed the question: read back before retrying. */ }
  if (!await item(asked.id)) throw Error("Вопрос не появился в списке");
}

async function close(id: string, note: string) {
  try {
    const result = await herder("goal_set", { me, topic, id, state: "done", needsOwner: false, note }, { onCut: "throw" });
    if (result?.task?.state === "done") return;
  } catch (_) { /* A cut may have closed the question. */ }
  if ((await item(id))?.state !== "done") throw Error("Вопрос не закрыт");
}

async function switchOne(proposal: Proposal, instances: string[]) {
  const answers: any[] = [];
  for (const instance_ref of instances) {
    let reply;
    try {
      reply = parsed(await mcp(target, "extension_set", {
        instance_ref, change: proposal.do === "off" ? "disable" : "project_only", kind: "skill", names: proposal.skills,
        ...(proposal.project ? { project: proposal.project } : {}),
      }, { onCut: "repeat" }));
    } catch (_) { /* An unconfirmed change is reported by name, never counted as success. */ }
    answers.push(reply?.instance_ref === instance_ref && Array.isArray(reply.results) ? reply : { instance_ref });
  }
  return applied(proposal, { instances: answers });
}

async function settle(asked: Pending, found: any) {
  if (!found && Number(await now()) < asked.until) {
    await askOwner(asked);
    found = await item(asked.id);
    if (!found) throw Error("Вопрос не появился в списке");
  }
  while (waiting(found)) {
    const remaining = asked.until - Number(await now());
    if (remaining <= 0) break;
    await sleep(Math.min(every, remaining));
    try { found = await item(asked.id); } catch (error) {
      if (Number(await now()) >= asked.until) throw error;
    }
  }
  if (found && found.state !== "done") {
    const answer = answerOf(found);
    const seen: string[] = await state.get("seen") ?? [];
    let note;
    if (answer === options[0]) {
      for (let i = asked.outcomes.length; i < asked.proposals.length; i++) {
        asked.outcomes.push(await switchOne(asked.proposals[i], asked.instances));
        await state.set("pending", asked);
      }
      await state.set("seen", [...new Set([...seen, ...asked.proposals.filter((_, i) => !asked.outcomes[i].failed.length).map(one => one.id)])]);
      note = summary(asked.outcomes);
    } else if (answer === options[2]) {
      const time = Number(await now()), quiet = live(await state.get("quiet"), time);
      for (const proposal of asked.proposals) quiet[proposal.id] = time + quietFor;
      await state.set("quiet", quiet);
      note = "Отложено на 30 дней, ничего не переключено.";
    } else {
      await state.set("seen", [...new Set([...seen, ...asked.proposals.map(one => one.id)])]);
      note = answer === options[1] ? "Владелец посмотрит сам на странице «Скиллы», ничего не переключено."
        : answer ? "Ответ не среди вариантов, ничего не переключено."
        : "Ответа не было 7 дней, ничего не переключено. Предложения остались на странице «Скиллы».";
    }
    await close(asked.id, note);
  }
  await state.set("pending", null);
}

export default async function main(args: { source?: string } = {}) {
  const scheduled = args?.source === "cron";
  if (scheduled) {
    const asked: Pending | null = await state.get("pending");
    if (asked) await settle(asked, await item(asked.id));
  }
  const time = Number(await now()), failed: string[] = [];
  const all = await read("discover_instances", {}, failed);
  const local = countedInstances(all?.instances ?? []);
  if (all && !local.length) failed.push("discover_instances: нет местных экземпляров");
  const skills: any[] = [], instances: string[] = [];
  for (const one of local) {
    const listing = await read("extension_list", { instance_ref: one.instance_ref, kind: "skill" }, failed, one.instance_ref);
    if (listing) {
      instances.push(one.instance_ref);
      skills.push(...skillsOf(listing));
    }
  }
  const projects = await read("discover_projects", {}, failed);
  let review: any = null;
  if (projects && instances.length) {
    try { review = await count({ now: time, skills, projects: projectsOf(projects), kept: live(await state.get("kept"), time) }); }
    catch (error) { failed.push(`count: ${reason(error)}`); }
  }
  if (review) failed.push(...(review.read?.failed ?? []));
  const proposals: Proposal[] = review?.proposals ?? [];
  const last = { at: time, window: review?.window ?? null, proposals, failed };
  await state.set("last", last);
  if (!scheduled || !proposals.length) return { ...last, asked: 0 };
  const seen: string[] = await state.get("seen") ?? [];
  const fresh = unseen(proposals, [...seen, ...Object.keys(live(await state.get("quiet"), time))]);
  if (!fresh.length) return { ...last, asked: 0 };
  const id = `${me}-${moscowDay(time)}`;
  const slot = (await state.list()).find(one => one.key === "pending");
  if (slot?.value || await item(id)) return { ...last, asked: 0 };
  const pending: Pending = { id, proposals: fresh, until: time + waitFor, instances, outcomes: [] };
  await state.set("pending", pending, { expectedRevision: slot?.revision ?? 0 });
  await settle(pending, null);
  return { ...last, asked: fresh.length };
}
