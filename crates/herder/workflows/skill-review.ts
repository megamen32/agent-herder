// Which skills nobody needs and which only one project uses. `herder-http --skill-review` counts from the chats; the owner decides.
// Save as skill-review on opencode-noticeplace-local. Needs trusted exec. Sunday 10:00 Moscow (07:00 UTC), shipped switched off:
// the page switches it with /api/workflow-automations. A run from the page or by hand asks nothing, it only refreshes the page.
export const on = { cron: "0 7 * * 0", enabled: false };

const topic = "agent-herder", me = "skill-review", target = "mcp:shell:server-100:agent-herder";
const day = 86400000, days = 35, every = 10 * 60000, waitFor = 7 * day, quietFor = 30 * day;
export const options = ["Сделать всё предложенное", "Посмотрю сам на странице «Скиллы»", "Не сейчас"];

export type Proposal = { id: string; skills: string[]; do: "off" | "project"; project: string | null; chats: number; lastUsedMs: number; reason: string };
export type Pending = { id: string; proposals: Proposal[]; until: number };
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
export const countedInstances = (instances: any[]) => instances.filter((one: any) => ["opencode", "codex"].includes(one.harness));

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
export const itemText = (proposals: Proposal[], date: string) =>
  `Skill review of ${date} (workflow ${me}, ${days}-day window): ${proposals.length} proposals to switch skills off or to keep them in one project only. `
  + `The workflow asked the owner in the question of this item and applies the answer itself: switch nothing and do not settle the question. `
  + `The proposals are in the state "last" of the workflow ${me}.`;

// Pure: the owner's answer to the item's question, from the answer itself or from the note it became.
export function answerOf(item: any) {
  const said = item?.answered?.answer;
  if (typeof said === "string" && said.trim()) return said.trim();
  const note = typeof item?.note === "string" ? item.note : "";
  return /^The owner's answer: (.*) \(asked: [\s\S]*\)$/.exec(note)?.[1].trim();
}
// Pure: the item still waits for the owner.
export const waiting = (item: any) => !answerOf(item) && !!item?.question;

// Pure: what one row of a switch receipt says. "none": that harness has no such skill.
export function receipt(row: any): "done" | "same" | "failed" | "none" {
  const code = row?.code ?? row?.error;
  if (code === "not_present") return "none";
  if (code || row?.effect === "pending" || row?.effect === "unknown" || row?.outcome === "not_confirmed") return "failed";
  return row?.changed === false ? "same" : "done";
}

// Pure: what the switch did with one proposal, by skill name.
export function applied(proposal: Proposal, answer: any): Outcome {
  const instances: any[] = answer?.instances ?? [], rows = instances.flatMap(one => one.results ?? []);
  const outcome: Outcome = { skills: proposal.skills, do: proposal.do, project: proposal.project, done: [], same: [], failed: [] };
  for (const name of proposal.skills) {
    const mine = rows.filter((row: any) => row.name === name), said = mine.map(receipt), bad = mine.find((row: any) => receipt(row) === "failed");
    if (bad) outcome.failed.push([name, String(bad.code ?? bad.error)]);
    else if (said.includes("done")) outcome.done.push(name);
    else if (said.length) outcome.same.push(name); // already so, or no harness has it any more
    else outcome.failed.push([name, String(instances.find(one => one.error || one.code)?.error ?? instances.find(one => one.code)?.code ?? "no receipt")]);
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
  const r = await exec({ argv: ["bash", "-c", tool, me, String(days), ""], stdin: JSON.stringify(request), timeoutMs: 10 * 60000 });
  if (r.exitCode !== 0 || r.timedOut || r.truncated) throw Error(`${r.truncated ? "answer too long" : `exit ${r.exitCode}`}: ${r.stderr.trim().split("\n").pop()}`);
  return JSON.parse(r.stdout);
}

// One herder read; a failure names its source and gives nothing.
async function read(name: string, args: unknown, failed: string[], label = "") {
  try { return parsed(await herder(name, args as { [key: string]: unknown })); }
  catch (error) { failed.push(`${name}${label ? ` ${label}` : ""}: ${reason(error)}`); return null; }
}

// The item as the list has it: null when it is not there, undefined when the read failed.
async function item(id: string) {
  try {
    const found = parsed(await herder("goal_list", { topic, id }, { select: { item: { note: true, question: true, answered: { answer: true } } } }));
    return found?.item ?? null;
  } catch (error) { return /task_not_found/.test(reason(error)) ? null : undefined; }
}

const close = (id: string, note: string) => herder("goal_set", { me, topic, id, state: "done", needsOwner: false, note });

// The switch of the owner cabinet: every instance is asked for the names it has, as the page does. Safe to repeat.
async function switchOne(proposal: Proposal, instances: any[]) {
  const answers: any[] = [];
  for (const one of instances) {
    answers.push(parsed(await mcp(target, "extension_set", {
      instance_ref: one.instance_ref, change: proposal.do === "off" ? "disable" : "project_only", kind: "skill", names: proposal.skills,
      ...(proposal.project ? { project: proposal.project } : {}),
    }, { onCut: "repeat" })));
  }
  return applied(proposal, { instances: answers });
}

// The item asked earlier: wait for the owner's answer, then do what it says. A lost run goes on from here.
async function settle(asked: Pending, instances: any[]) {
  let found: any;
  for (;;) {
    found = await item(asked.id);
    if (found === null || !waiting(found) || Number(await now()) >= asked.until) break;
    await sleep(every);
  }
  const answer = found ? answerOf(found) : undefined;
  if (found === null) {
    // The run stopped before the question reached the list: the owner has not seen it, so it is asked again.
    const seen: string[] = await state.get("seen") ?? [];
    await state.set("seen", seen.filter(id => !asked.proposals.some(one => one.id === id)));
  } else if (answer === options[0]) {
    // Without the instances nothing is switched and the item stays for the next run.
    if (!instances.length) throw Error("no instance answered, nothing is switched");
    const outcomes: Outcome[] = [];
    for (const proposal of asked.proposals) outcomes.push(await switchOne(proposal, instances));
    await close(asked.id, summary(outcomes));
  } else if (answer === options[2]) {
    const time = Number(await now()), kept: Record<string, number> = live(await state.get("kept"), time);
    for (const proposal of asked.proposals) for (const name of proposal.skills) kept[name] = Math.max(kept[name] ?? 0, time + quietFor);
    await state.set("kept", kept);
    const seen: string[] = await state.get("seen") ?? [];
    await state.set("seen", seen.filter(id => !asked.proposals.some(one => one.id === id)));
    await close(asked.id, `Отложено на ${quietFor / day} дней, ничего не переключено.`);
  } else if (answer) {
    await close(asked.id, answer === options[1] ? "Владелец посмотрит сам на странице «Скиллы», ничего не переключено." : "Ответ не среди вариантов, ничего не переключено.");
  } else if (found && waiting(found)) {
    await close(asked.id, `Ответа не было ${waitFor / day} дней, ничего не переключено. Предложения остались на странице «Скиллы».`);
  }
  await state.set("pending", null);
}

export default async function main(args: { source?: string } = {}) {
  const failed: string[] = [], all: any[] = (await read("discover_instances", {}, failed))?.instances ?? [];
  const asked: Pending | null = await state.get("pending");
  if (asked) await settle(asked, all);
  const time = Number(await now());
  // The counting reads the chats of OpenCode and Codex, so it judges the skills of those instances.
  const instances: any[] = countedInstances(all);
  const skills: any[] = [];
  for (const one of instances) skills.push(...skillsOf(await read("extension_list", { instance_ref: one.instance_ref, kind: "skill" }, failed, one.instance_ref)));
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
  const seen: string[] = await state.get("seen") ?? [], fresh = unseen(proposals, seen);
  const result = { ...last, asked: 0 };
  // Without the projects or the counting the verdicts would be wrong; a source that is only missing narrows them, and is named in `last`.
  if (args?.source !== "cron" || !projects || !review || !fresh.length) { await report(result); return result; }
  const date = moscowDay(time), pending: Pending = { id: `${me}-${date}`, proposals: fresh, until: time + waitFor };
  // Noted first, asked last: a run that stops in between asks again, one that asked is never asked twice.
  await state.set("pending", pending);
  await state.set("seen", [...seen, ...fresh.map(one => one.id)]);
  await herder("goal_set", { me, topic, id: pending.id, state: "open", gain: "owner", title: title(fresh), text: itemText(fresh, date),
    question: { text: questionText(fresh), options } });
  await settle(pending, all);
  const done = { ...last, asked: fresh.length };
  await report(done);
  return done;
}
