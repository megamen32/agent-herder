// A report is data from a successful main-branch scan, never a command to execute.
// Install as ci-marks with the ordinary workflow_save; no model is used.
export const on = { cron: "15 4 * * *", webhook: { source: "github", event: "push", match: { ref: "refs/heads/main" } } };

const me = "ci-marks", day = 86400000;
const slug = /^(?!(?:constructor|prototype)$)[a-z0-9]+(?:-[a-z0-9]+)*$/;
const sha = /^[a-f0-9]{40}$/;
const sizes = { S: 2, M: 5, L: 14 };
type Size = keyof typeof sizes;
export type Mark = {
  id: string; kind: string; size: Size | null; to: string | null; by: string | null;
  when: string | null; done: string | null; parent: string | null; item: string | null;
  moved: number; where: string; text: string; scope_lines: number; uses_left: number | null;
  count: number | null; when_true: boolean; state: string; problems: string[];
  rule?: string; rule_source?: string; who?: "owner" | null;
};
type PolicyEvidence = { id: string; rule?: string; outcome?: "red" | "fixed" | "exemption"; frozenLinesAdded?: number };
export type Report = { repo: string; commit: string; parent: string | null; marks: Mark[];
  future_tests: Record<string, string>; rule_problems?: string[]; probes?: Record<string, boolean>; policy?: PolicyEvidence[] };
export type Item = { id: string; state: string; from?: string; note?: string; after?: string[]; until?: string;
  level?: string; measure?: Record<string, string>; question?: { text: string }; assignee?: string;
  parent?: string; size?: Size; };
type Track = { mark: Mark; first: number; fired: number | null; lastChange: string; lastSeen: string;
  asked: boolean; removed?: string; missing?: boolean };
type Managed = { block: string; after: string[]; until?: string; previousUntil?: string };
type Metrics = { policy: Record<string, PolicyEvidence>; completed: { id: string; size: Size; days: number; commit: string }[];
  directionWeeks: Record<string, Record<string, number>>; moved: Record<string, number>; };
type Saved = { head?: string; lastReport?: Report; tracks: Record<string, Track>; managed: Record<string, Managed>; metrics: Metrics };
type Fields = Record<string, unknown>;
type Action = { id: string; fields: Fields };
type Plan = { actions: Action[]; next: Saved; overdue: string[]; diagnostics: string[] };
export const emptyState = (): Saved => ({ tracks: {}, managed: {}, metrics: { policy: {}, completed: [], directionWeeks: {}, moved: {} } });
const target = (repo: string, mark: Mark) => mark.item || `mark-${repo}-${mark.id}`;
const closed = (item?: Item) => item?.state === "done" || item?.state === "cancelled";
const clean = (s: string, max = 800) => s.replace(/[\u0000-\u001f\u007f]/g, " ").trim().slice(0, max);
const validMark = (m: Mark) => typeof m.id === "string" && slug.test(m.id)
  && ["remove", "frozen", "change", "no-new-use", "count", "grow"].includes(m.kind)
  && (m.size === "S" || m.size === "M" || m.size === "L") && Array.isArray(m.problems) && !m.problems.length
  && (m.item === null || typeof m.item === "string" && slug.test(m.item))
  && (m.parent === null || typeof m.parent === "string" && slug.test(m.parent))
  && typeof m.where === "string" && typeof m.text === "string" && Number.isSafeInteger(m.moved) && m.moved >= 0
  && (m.rule === undefined || (typeof m.rule === "string" && !!m.rule
    && m.kind === "remove" && !!m.when && m.item === null && typeof m.rule_source === "string"
    && (m.who == null || m.who === "owner")))
  && [m.scope_lines, m.uses_left ?? 0, m.count ?? 0].every(n => Number.isSafeInteger(n) && n >= 0);
const own = (item?: Item) => item?.from === me;
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const titleKind: Record<string, string> = { remove: "Убрать", frozen: "Заменить", change: "Изменить",
  "no-new-use": "Убрать оставшиеся применения", count: "Довести счётчик", grow: "Добавить недостающее" };
const title = (mark: Mark) => clean(mark.rule
  ? `${mark.who === "owner" ? "Решить, оставить ли правило" : "Убрать правило"}: ${mark.rule.replace(/^[-*] /, "")}`
  : `${titleKind[mark.kind]}: ${mark.text}`, 80);
const facts = (mark: Mark, track: Track) => [
  `Метка ${mark.id} (${mark.kind}): ${clean(mark.text)}`,
  ...(mark.rule ? [`Правило: ${clean(mark.rule)}`, `Почему и откуда: ${clean(mark.text)} (${clean(mark.rule_source ?? "")}).`] : []),
  `Место: ${clean(mark.where)}; замена: ${clean(mark.to || "не указана")}.`,
  `Строк: ${mark.scope_lines}; применений: ${mark.uses_left ?? "не измерено"}; счётчик: ${mark.count ?? "не измерено"}.`,
  `Последнее изменение метки: ${track.lastChange}; перенесено: ${mark.moved}.`,
].join("\n");

type Wait = { ready: boolean; after?: string; reason?: string };
function condition(report: Report, mark: Mark, items: Item[]): Wait {
  const w = mark.when;
  if (!w) return { ready: true };
  if (w.startsWith("item:")) {
    const id = w.slice(5);
    return closed(items.find(x => x.id === id)) ? { ready: true } :
      { ready: false, after: slug.test(id) && id !== target(report.repo, mark) ? id : undefined, reason: w };
  }
  if (w.startsWith("mark:")) {
    const other = report.marks.find(m => m.id === w.slice(5));
    if (!other) return { ready: true };
    const dep = target(report.repo, other);
    return { ready: false, after: validMark(other) && dep !== target(report.repo, mark)
      && !closed(items.find(x => x.id === dep)) ? dep : undefined, reason: w };
  }
  const ready = w === "count0" ? mark.count === 0 :
    w.startsWith("test:") ? report.future_tests?.[w.slice(5)] === "pass" :
    w.startsWith("probe:") ? report.probes?.[w.slice(6)] === true :
    /^(gone:|unused:)/.test(w) && mark.when_true === true;
  return { ready, reason: ready ? undefined : w };
}
// Civil-from-days inverse (the workflow sandbox has no Date).
function endOfDate(value: string): number {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!match) return NaN;
  const y = Number(match[1]), m = Number(match[2]), d = Number(match[3]);
  const leap = y % 4 === 0 && (y % 100 !== 0 || y % 400 === 0);
  if (m < 1 || m > 12 || d < 1 || d > [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m - 1]) return NaN;
  const adjusted = y - (m <= 2 ? 1 : 0), era = Math.floor(adjusted / 400), yoe = adjusted - era * 400;
  const doy = Math.floor((153 * (m + (m > 2 ? -3 : 9)) + 2) / 5) + d - 1;
  return (era * 146097 + yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy - 719468 + 1) * day - 1;
}
function deadline(mark: Mark, track: Track, now: number, lead: Record<Size, number>) {
  const explicit = mark.by ? endOfDate(mark.by) : NaN;
  const red = Number.isFinite(explicit) ? explicit : (!mark.by && mark.when && track.fired !== null
    ? track.fired + lead[mark.size!] * day : NaN);
  return { urgent: Number.isFinite(red) && red - now <= lead[mark.size!] * day, overdue: red < now };
}
function noteWithBlock(note: string, old: string, next: string) {
  // Remove only the exact block this workflow previously wrote; keep an edited owner note.
  if (next && note.includes(next)) return note;
  const base = old && note.includes(old) ? note.replace(old, "").trimEnd() : note.trimEnd();
  return [base, next].filter(Boolean).join("\n\n");
}
// Monday-based week, keyed by its starting UTC epoch day.
function week(now: number) { return String(Math.floor((now / day + 3) / 7) * 7 - 3); }
function reportProblem(report: Report): string | null {
  if (report.rule_problems !== undefined && (!Array.isArray(report.rule_problems) || report.rule_problems.length))
    return "Повреждён файл причин правил; отсутствие метки не подтверждено";
  if (!slug.test(report.repo) || !sha.test(report.commit) || (report.parent !== null && !sha.test(report.parent))
    || !Array.isArray(report.marks) || !report.future_tests || typeof report.future_tests !== "object") return "Некорректный отчёт";
  const ids = new Set<string>();
  for (const mark of report.marks) {
    if (!mark || typeof mark.id !== "string" || ids.has(mark.id)) return "Повтор или отсутствие ID метки";
    ids.add(mark.id);
  }
  return null;
}

// Pure: independent of GitHub, goal store, wall clock and runtime permissions.
export function plan(report: Report, items: Item[], previous: Saved, now: number, lead = sizes): Plan {
  const next: Saved = JSON.parse(JSON.stringify(previous)), actions: Action[] = [], overdue: string[] = [], diagnostics: string[] = [];
  const invalid = reportProblem(report);
  if (invalid) return { actions, next, overdue, diagnostics: [invalid] };
  const existing = new Map(items.map(item => [item.id, item]));
  const known = new Set(report.marks.map(mark => mark.id));
  const groups = new Map<string, { track: Track; wait: Wait; urgent: boolean; late: boolean }[]>();
  const directions = new Map<string, Mark[]>();
  const goneByTarget = new Map<string, string[]>();
  for (const mark of report.marks) {
    if (!validMark(mark)) { diagnostics.push(`Некорректная метка ${clean(mark.id)}`); continue; }
    const key = target(report.repo, mark), old = previous.tracks[mark.id];
    if (old?.removed) { diagnostics.push(`Метка ${mark.id} появилась снова после удаления; нужна новая карточка`); continue; }
    const wait = condition(report, mark, items);
    const track: Track = {
      mark, first: old?.first ?? now, fired: (old?.mark.when === mark.when ? old?.fired : null) ?? (wait.ready ? now : null),
      lastChange: old && same(old.mark, mark) ? old.lastChange : report.commit,
      lastSeen: report.commit, asked: old?.asked ?? false,
    };
    next.tracks[mark.id] = track;
    next.metrics.moved[mark.id] = mark.moved;
    // Keep an unfired rule in the verified report, but don't file work until its cause is gone.
    if (mark.rule && !wait.ready && !existing.has(key)) continue;
    const timing = deadline(mark, track, now, lead);
    if (timing.overdue || mark.state === "overdue") overdue.push(key);
    groups.set(key, [...(groups.get(key) ?? []), { track, wait, urgent: timing.urgent || ["overdue", "soon"].includes(mark.state), late: timing.overdue || mark.state === "overdue" }]);
    if (mark.parent) directions.set(mark.parent, [...(directions.get(mark.parent) ?? []), mark]);
  }
  // Missing reports or gaps cannot prove removal. Only the exact first-parent transition can.
  for (const [id, old] of Object.entries(previous.tracks)) {
    if (known.has(id) || old.removed) continue;
    if (report.parent !== old.lastSeen || report.marks.some(mark => !validMark(mark))) {
      next.tracks[id] = { ...old, missing: true };
      diagnostics.push(`Нет точного коммита удаления ${id}`);
      continue;
    }
    const key = target(report.repo, old.mark);
    next.tracks[id] = { ...old, removed: report.commit, missing: false };
    next.metrics.completed.push({ id, size: old.mark.size!, days: Math.max(0, (now - (old.fired ?? old.first)) / day), commit: report.commit });
    goneByTarget.set(key, [...Object.values(next.tracks).filter(t => t.removed && target(report.repo, t.mark) === key)
        .map(t => `${t.mark.id} удалена коммитом ${t.removed}`), `${id} удалена коммитом ${report.commit}`]);
    if (old.mark.parent && !directions.has(old.mark.parent)) directions.set(old.mark.parent, []);
  }
  for (const [key, entries] of groups) {
    const prior = existing.get(key), managed = previous.managed[key];
    const adopted = entries.some(e => !!e.track.mark.item);
    if (adopted && !prior) { diagnostics.push(`Нет дела для метки: ${key}`); continue; }
    if (!adopted && prior && !own(prior)) { diagnostics.push(`ID занят другим делом: ${key}`); continue; }
    const block = [
      "CI-метки (данные из main):",
      ...entries.map(({track, wait, urgent, late}) => [
        facts(track.mark, track),
        wait.ready && track.mark.when ? `Условие выполнено: ${clean(track.mark.when)}.` :
          wait.ready ? "Открыта без условия." : `Ожидание: ${clean(wait.reason || "условие не доказано")}.`,
        urgent ? `Срочно: ${late ? "срок прошёл" : "срок близок"}${!wait.ready ? "; срок раньше условия" : ""}.` : "",
      ].filter(Boolean).join("\n")),
      ...(goneByTarget.get(key) ?? []),
      `Меток в работе: ${entries.length}.`,
    ].join("\n");
    goneByTarget.delete(key);
    const fields: Fields = {};
    const m = entries[0].track.mark;
    if (!prior) {
      Object.assign(fields, { state: "open", ...(m.who === "owner" ? {} : { size: m.size }), title: title(m),
        text: m.rule
          ? `${m.who === "owner" ? "Это вопрос, не поручение удалить правило. Без отдельного согласия правило сохраняется." : "Сверить, что причина исчезла. Удалить правило и запись о нём; доказать, что вред не вернулся."}\n${facts(m, entries[0].track)}`
          : `Метка в коде (данные из main, сверить перед изменением):\n${facts(m, entries[0].track)}`,
        check: m.who === "owner" ? "Решение владельца записано; без согласия правило не менялось."
          : `Метка ${m.id} исчезла из main.${m.rule ? " Независимая проверка подтверждает: исходный вред не вернулся." : ""}${m.done ? ` Проверка: ${clean(m.done)}.` : ""}`,
        ...(m.parent && m.parent !== key && existing.has(m.parent) ? { parent: m.parent } : {}),
      });
    }
    if (!adopted && prior?.state === "open" && !prior.assignee) {
      const old = previous.tracks[m.id]?.mark;
      if (m.parent && !prior.parent && m.parent !== key && existing.has(m.parent)) fields.parent = m.parent;
      if (!m.rule && old && !same(old, m)) Object.assign(fields, { size: m.size, title: title(m),
        text: `Метка в коде (данные из main, сверить перед изменением):\n${facts(m, entries[0].track)}`,
        check: `Метка ${m.id} исчезла из main.${m.done ? ` Проверка: ${clean(m.done)}.` : ""}` });
    }
    const note = noteWithBlock(prior?.note ?? "", managed?.block ?? "", block);
    if (note !== (prior?.note ?? "")) fields.note = note;

    // Preserve unrelated waits. An active/closed or owner-blocked adopted task is not re-scheduled.
    const allWaiting = entries.every(e => !e.wait.ready);
    const oldAfter = prior?.after ?? [];
    const externalAfter = oldAfter.filter(x => !managed?.after.includes(x));
    const oldUntil = prior?.until ?? "";
    const baseUntil = oldUntil === managed?.until ? managed.previousUntil ?? "" : oldUntil;
    let added = managed?.after ?? [], appliedUntil = managed?.until, previousUntil = managed?.previousUntil;
    if (!prior || !closed(prior) && prior.state === "open" && !prior.assignee) {
      const pending = allWaiting ? entries.map(e => e.wait) : [];
      added = [...new Set(pending.flatMap(w => w.after && !externalAfter.includes(w.after) ? [w.after] : []))].sort();
      const after = [...externalAfter, ...added];
      if (!same(after, oldAfter)) fields.after = after;
      const reasons = pending.filter(w => !w.after).map(w => clean(w.reason || "неизвестное условие")).join(", ");
      const until = [baseUntil, reasons && `CI-метки ждут: ${reasons}`].filter(Boolean).join("; ");
      if (until !== oldUntil) fields.until = until;
      appliedUntil = reasons ? until : undefined;
      previousUntil = reasons ? baseUntil : undefined;
    }
    // Ask only once. Existing owner question must never be displaced.
    const askable = entries.filter(e => !e.track.mark.rule && e.track.mark.moved >= 2 && !e.track.asked);
    if (!prior && m.rule && m.who === "owner") {
      fields.question = { text: `${title(m)}? Причина: ${clean(m.text, 220)}. Условие выполнено: ${clean(m.when ?? "", 120)}. Без вашего согласия правило останется.`,
        options: ["Разрешаю проверить и снять", "Оставить правило"] };
    } else if (askable.length && !prior?.question && !closed(prior) && !prior?.assignee) {
      fields.question = { text: `Срок работы «${title(askable[0].track.mark)}» переносили дважды. Что сделать?`,
        options: ["Сделать сейчас", "Отложить ещё", "Отказаться"] };
      for (const e of askable) e.track.asked = true;
    }
    next.managed[key] = { block, after: added, until: appliedUntil, previousUntil };
    if (Object.keys(fields).length) actions.push({ id: key, fields });
  }
  for (const [key, removed] of goneByTarget) {
    const item = existing.get(key);
    if (!item) continue;
    const outstanding = Object.values(next.tracks).filter(t => !t.removed && target(report.repo, t.mark) === key);
    const block = ["CI-метки (данные из main):", ...removed, `Меток осталось: ${outstanding.length}.`].join("\n");
    const note = noteWithBlock(item.note ?? "", previous.managed[key]?.block ?? "", block);
    const fields: Fields = { note };
    if (own(item) && !Object.values(next.tracks).some(t => !!(t.mark.item || t.mark.rule) && target(report.repo, t.mark) === key) && !outstanding.length && key.startsWith(`mark-${report.repo}-`) && !closed(item))
      fields.state = "done";
    actions.push({ id: key, fields });
    next.managed[key] = { block, after: [], until: undefined };
  }
  for (const [id, marks] of (report.marks.some(mark => !validMark(mark)) ? [] : directions)) {
    const knownItem = existing.get(id);
    const total = (f: (m: Mark) => number) => marks.reduce((n, m) => n + f(m), 0);
    const reading = `Меток: ${marks.length}; строк: ${total(m => m.scope_lines)}; использований: ${total(m => m.count ?? m.uses_left ?? 0)}`;
    const measure = { what: "CI-метки и объём оставшейся работы", now: reading };
    if (knownItem && (!knownItem.measure || knownItem.measure.now !== reading || knownItem.measure.what !== measure.what)) {
      const action = actions.find(a => a.id === id);
      if (action) action.fields.measure = measure; else actions.push({ id, fields: { measure } });
    }
    const weeks = next.metrics.directionWeeks[id] ?? {};
    next.metrics.directionWeeks[id] = { ...weeks, [week(now)]: marks.length };
  }
  // Policy evidence is optional until the scanner exports it. Missing ≠ zero.
  for (const e of report.policy ?? []) if (typeof e?.id === "string" && /^[a-zA-Z0-9:.-]{1,120}$/.test(e.id) && !Object.prototype.hasOwnProperty.call(next.metrics.policy, e.id))
    next.metrics.policy[e.id] = e;
  next.head = report.commit;
  next.lastReport = report;
  return { actions, next, overdue: [...new Set(overdue)], diagnostics };
}

// Reports are produced by main CI. Do not fetch or execute code from a PR or
// run repository-supplied probe commands on this host. Only the exact artifact
// for the verified main commit, and its GitHub-verified parent, can close items.
type Repo = { repository: string; topic: string; branch: string };
type Settings = { repos: Repo[]; lead?: Record<Size, number>;
  probes?: Record<string, { argv: string[]; cwd?: string }> };
const defaults: Settings = { repos: [
  { repository: "megamen32/agent-herder", topic: "agent-herder", branch: "main" },
  { repository: "megamen32/bezhands", topic: "bezhands", branch: "main" },
  { repository: "megamen32/bezbrowser", topic: "bezbrowser", branch: "main" },
] };
type Stored = { data: Saved; leaseUntil?: number; overdue?: string[]; verifiedAt?: number };
function validRepo(r: Repo) {
  return r && /^[a-zA-Z0-9_.-]+\/[a-zA-Z0-9_-]+$/.test(r.repository)
    && slug.test(r.topic) && r.branch === "main" && r.repository.split("/")[1] === r.topic;
}
const collect = `set -eu
export HOME=~
repo="$1"; commit="$2"
if [ -z "$commit" ]; then
  commit=$(gh api "repos/$repo/commits/main" --jq .sha)
fi
parent=$(gh api "repos/$repo/commits/$commit" --jq '.parents[0].sha // ""')
entry=$(gh api "repos/$repo/actions/artifacts?name=ci-marks-report&per_page=100" --jq '[.artifacts[]|select(.expired|not)|select(.workflow_run.head_branch=="main" and .workflow_run.head_sha=="'$commit'")]|sort_by(.created_at)|last|if . then [.id,.workflow_run.id]|@tsv else empty end')
read -r artifact run <<< "$entry"
if [ -n "$artifact" ] && [ "$(gh api "repos/$repo/actions/runs/$run" --jq '.status=="completed" and .conclusion=="success" and (.event=="push" or .event=="schedule") and .head_branch=="main" and .head_sha=="'$commit'"')" != true ]; then
  artifact=""
fi
if [ -z "$artifact" ]; then
  printf '{"missing":true,"commit":"%s"}\\n' "$commit"
  exit 0
fi
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
gh api "repos/$repo/actions/artifacts/$artifact/zip" > "$tmp/report.zip"
python3 - "$tmp/report.zip" "\${repo#*/}" "$commit" "$parent" <<'PY'
import json,sys,zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    info = z.getinfo("report.json")
    if info.file_size > 524288: raise ValueError("CI mark report too large")
    report = json.loads(z.read(info))
if report.get("repo") != sys.argv[2] or report.get("commit") != sys.argv[3]:
    raise ValueError("wrong CI mark report commit or repository")
report["parent"] = sys.argv[4] or None
print(json.dumps(report, ensure_ascii=False))
PY`;

// Walk back only first-parent report receipts, bounded; if any are missing,
// the planner may file current marks but will not close an unproved absence.
async function reports(repo: Repo, previous: Saved, afterPush: boolean): Promise<Report[]> {
  const read = async (commit: string) => {
    const result = await exec({ argv: ["bash", "-c", collect, "ci-marks", repo.repository, commit],
      timeoutMs: 30000, maxOutputBytes: 524288, onCut: "repeat" });
    if (result.exitCode !== 0 || result.timedOut || result.truncated) throw Error("Не удалось получить отчёт CI");
    return JSON.parse(result.stdout) as Report & { missing?: boolean };
  };
  let report = await read("");
  // A push reaches us before its report job; wait briefly for that exact SHA.
  for (let attempt = 0; afterPush && report.missing && attempt < 4; attempt++) {
    await sleep(30000); report = await read("");
  }
  if (report.missing) return previous.head === report.commit && previous.lastReport ? [previous.lastReport] : [];
  const found: Report[] = [report];
  for (let i = 0; i < 10 && previous.head && report.parent && report.parent !== previous.head
    && report.commit !== previous.head; i++) {
    const before = await read(report.parent);
    if (before.missing || before.commit === report.commit) break;
    found.push(before); report = before;
  }
  // An old report must not overwrite state. A same-head scan is still useful
  // for deadline and weekly readings; ancestors are applied only after the
  // previous head was seen or as a contiguous suffix newer than it.
  if (found[0].commit === previous.head) return [found[0]];
  if (previous.head && found[found.length - 1].commit !== previous.head
      && found[found.length - 1].parent !== previous.head) return [found[0]];
  if (found[found.length - 1].commit === previous.head) found.pop();
  return found.reverse();
}
// Only explicitly registered, owner-reviewed probes for a known repo can run.
// No command from a mark or a GitHub manifest is ever passed to the shell.
async function evaluatedProbes(report: Report, repo: Repo, settings: Settings): Promise<Report> {
  const values: Record<string, boolean> = {};
  const names = [...new Set(report.marks.flatMap(m => typeof m.when === "string" && m.when.startsWith("probe:")
    ? [m.when.slice(6)] : []))].filter(name => /^[a-zA-Z0-9.-]{1,120}$/.test(name)).sort();
  for (const name of names) {
    const key = repo.repository + "/" + name;
    if (!settings.probes || !Object.prototype.hasOwnProperty.call(settings.probes, key)) continue;
    const probe = settings.probes[key];
    if (!Array.isArray(probe?.argv) || !probe.argv.length || !probe.argv.every(a => typeof a === "string")) continue;
    try {
      const result = await exec({ argv: ["sh", "-c", 'exec "$@" >/dev/null 2>&1', "ci-marks-probe", ...probe.argv],
        cwd: probe.cwd, timeoutMs: 15000, maxOutputBytes: 1024, onCut: "repeat" });
      values[name] = result.exitCode === 0 && !result.timedOut && !result.cancelled;
    } catch { values[name] = false; }
  }
  return { ...report, probes: values };
}
function changed(answer: any, id: string) {
  if (!answer || answer.code || answer.heldBy || answer.effect === "none"
      || answer.task?.id !== id) throw Error("Не подтверждена запись дела: " + id);
}
export default async function main(event: { source?: string; event?: string; payload?: { ref?: string; repository?: { full_name?: string } } } = {}) {
  const settings: Settings = await state.get("settings") ?? defaults;
  if (!Array.isArray(settings.repos)) return { error: "Некорректный список репозиториев" };
  const lead = Object.fromEntries(Object.entries(sizes).map(([k, v]) => {
    const n = settings.lead?.[k as Size]; return [k, Number.isInteger(n) && n! >= 1 && n! <= 365 ? n : v];
  })) as Record<Size, number>;
  // A webhook is a hint, not authorization to read or mutate a new repository.
  const push = event.source === "github" && event.event === "push";
  if (push && event.payload?.ref !== "refs/heads/main") return { skipped: "not main" };
  const time = await now();
  const result: Record<string, unknown> = {};
  for (const repo of settings.repos.filter(validRepo)) {
    if (push && event.payload?.repository?.full_name !== repo.repository) continue;
    const key = "repo/" + repo.repository;
    const saved = (await state.list()).find(row => row.key === key);
    const old = saved?.value as Stored | null;
    let data: Saved = old?.data ?? emptyState();
    let overdueIds = old?.overdue ?? [], verifiedAt = old?.verifiedAt;
    if (((saved?.value as Stored | null)?.leaseUntil ?? 0) > time) {
      result[repo.topic] = "уже проверяется"; continue;
    }
    let revision: number | undefined;
    try {
      revision = (await state.set(key, { data, overdue: overdueIds, verifiedAt, leaseUntil: time + 10 * 60000 }, { expectedRevision: saved?.revision ?? 0 })).revision;
      const snapshots = await reports(repo, data, push);
      if (!snapshots.length) { result[repo.topic] = "нет отчёта точного main"; continue; }
      const diagnostics: string[] = [];
      let writes = 0;
      for (const rawReport of snapshots) {
        const report = await evaluatedProbes(rawReport, repo, settings);
        const raw = await herder("goal_list", { topic: repo.topic, all: true }, { select: { tasks: [{
          id: true, state: true, from: true, note: true, after: true, until: true, level: true, measure: true, question: true, assignee: true, parent: true, size: true,
        }] } });
        const listed = typeof raw === "string" ? JSON.parse(raw) : raw;
        if (!Array.isArray(listed?.tasks)) throw Error("Не подтверждён список дел");
        const planned = plan(report, listed.tasks, data, time, lead);
        for (const action of planned.actions) {
          const answer = await herder("goal_set", { topic: repo.topic, me, id: action.id, ...action.fields });
          changed(typeof answer === "string" ? JSON.parse(answer) : answer, action.id);
          writes++;
        }
        // Keep only completed action batches; a failed write is retried from
        // readback of stable IDs and exact note blocks on the next run.
        data = planned.next;
        overdueIds = planned.overdue; verifiedAt = time;
        revision = (await state.set(key, { data, overdue: overdueIds, verifiedAt, leaseUntil: time + 10 * 60000 }, { expectedRevision: revision })).revision;
        diagnostics.push(...planned.diagnostics);
      }
      result[repo.topic] = { writes, commit: data.head, overdue: overdueIds, diagnostics,
        metrics: data.metrics, policyEvidence: Object.keys(data.metrics.policy).length || "не измерено" };
    } catch (error) {
      result[repo.topic] = String((error as Error).message ?? error).slice(0, 300);
    } finally {
      if (revision !== undefined) {
        try { await state.set(key, { data, overdue: overdueIds, verifiedAt }, { expectedRevision: revision }); }
        catch { result[repo.topic] = "Запись состояния изменилась, повторит следующий запуск"; }
      }
    }
  }
  // The daily-check workflow can show overdue IDs as one line from this
  // result without asking an AI. No notifications are sent by this recipe.
  return result;
}
