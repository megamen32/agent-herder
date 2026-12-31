import * as React from "react";
import type { RequestDisk } from "./browse.js";
import type { Marks } from "./review.js";
import { MACHINES, type Machine } from "./model.js";

type Scope = { host: Machine; path: string };
type ScopeStatus = "complete" | "partial" | "unavailable";
type CopyGroup = {
  bytes_per_file: number;
  can_plan?: boolean;
  members: { host: Machine; paths: string[] }[];
};
export type CopyReport = {
  scopes: (Scope & { status: ScopeStatus })[];
  groups: CopyGroup[];
};

const statusLabel: Record<ScopeStatus, string> = {
  complete: "Выборка проверена", partial: "Проверено не всё", unavailable: "Недоступно",
};

const machineName = (host: Machine) => MACHINES.find(machine => machine.id === host)?.label ?? host;

function sensibleFolder(path: string) {
  return path.startsWith("/") && !path.includes("\0")
    && path.slice(1).split("/").every(part => part && part !== "." && part !== "..");
}

export function copyPaths(report: CopyReport | undefined, host: Machine) {
  return new Set(report?.groups.flatMap(group => group.members
    .filter(member => member.host === host).flatMap(member => member.paths)));
}

function MarkCopies({ members, marks }: { members: CopyGroup["members"]; marks: Marks }) {
  const paths = members.flatMap(member => member.paths);
  const keeperId = React.useId();
  const [keep, setKeep] = React.useState("");
  const plan = { keep, remove: paths.filter(path => path !== keep) };
  const problem = keep ? marks.copyProblem(plan) : undefined;
  const alreadyMarked = keep && paths.every(marks.reserved);
  return <div className="disk-copy-form">
    <div className="field disk-picker">
      <label htmlFor={keeperId}>Какой файл оставить</label>
      <select id={keeperId} value={keep} disabled={marks.locked || !!alreadyMarked} onChange={event => setKeep(event.target.value)}>
        <option value="">Выберите файл</option>
        {paths.map(path => <option value={path} key={path}>{path}</option>)}
      </select>
    </div>
    <button className="btn" type="button" disabled={marks.locked || !keep || !!problem}
      onClick={() => marks.markCopies(plan)}>Отметить копии к удалению</button>
    {alreadyMarked ? <p className="hint" role="status">Отмечено. Файлы не изменились.</p>
      : problem && <p className="hint" role="status">{problem}</p>}
  </div>;
}

export function DiskCopies({ host, path, request, marks, onReport }: {
  host: Machine; path: string; request: RequestDisk; marks: Marks;
  onReport: (report: CopyReport | undefined) => void;
}) {
  const [comparisonHost, setComparisonHost] = React.useState(host);
  const [comparisonPath, setComparisonPath] = React.useState("");
  const [report, setReport] = React.useState<CopyReport>();
  const [issue, setIssue] = React.useState<string>();
  const [pending, setPending] = React.useState(false);
  const active = React.useRef<AbortController | null>(null);
  React.useEffect(() => () => active.current?.abort(), []);

  async function search(event: React.FormEvent) {
    event.preventDefault();
    if (active.current || !sensibleFolder(path)) return;
    if (comparisonPath && (!sensibleFolder(comparisonPath) || (comparisonHost === host && comparisonPath === path))) {
      setIssue("Укажите другой абсолютный путь к папке, не корень диска.");
      return;
    }
    const controller = new AbortController();
    active.current = controller;
    setIssue(undefined);
    setReport(undefined);
    onReport(undefined);
    setPending(true);
    const scopes: Scope[] = [{ host, path }];
    if (comparisonPath) scopes.push({ host: comparisonHost, path: comparisonPath });
    try {
      const result = await request<CopyReport>("/api/disks/copies", {
        method: "POST", body: JSON.stringify({ scopes }),
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]),
      });
      if (controller.signal.aborted) return;
      setReport(result);
      onReport(result);
    } catch {
      if (!controller.signal.aborted) setIssue("Не удалось сравнить файлы. Можно попробовать ещё раз.");
    } finally {
      if (!controller.signal.aborted) {
        active.current = null;
        setPending(false);
      }
    }
  }

  return <section className="card disk-copies" aria-label="Копии файлов">
    <h2 className="section-title">Копии файлов</h2>
    <p className="hint">GrepMesh сравнит содержимое до 100 файлов в каждой указанной папке.
      Результат не доказывает, что целые папки одинаковы.</p>
    {path === "/" ? <p className="hint">Откройте папку внутри диска, чтобы искать копии.</p> :
      <form className="disk-copy-form" onSubmit={event => void search(event)}>
        <label className="field disk-picker">Машина для сравнения
          <select value={comparisonHost} disabled={pending} onChange={event => {
            const machine = MACHINES.find(machine => machine.id === event.target.value);
            if (machine) setComparisonHost(machine.id);
          }}>
            {MACHINES.map(machine => <option value={machine.id} key={machine.id}>{machine.label}</option>)}
          </select>
        </label>
        <label className="field disk-picker">Папка для сравнения
          <input value={comparisonPath} disabled={pending} maxLength={4096} placeholder="Необязательно"
            onChange={event => setComparisonPath(event.target.value)} />
        </label>
        <button className="btn" type="submit" disabled={pending}>{pending ? "Сравниваем…" : "Найти копии"}</button>
      </form>}
    {pending && <p className="hint" role="status">Сравниваем содержимое файлов…</p>}
    {issue && <p className="notice wait" role="alert">{issue}</p>}
    {report && <>
      <ul className="rows" aria-label="Проверенные папки">{report.scopes.map(scope =>
        <li key={`${scope.host}:${scope.path}`} className="disk-candidate-path">
          <div className="row-top"><span>{machineName(scope.host)}</span><strong>{statusLabel[scope.status]}</strong></div>
          <div className="row-sub">{scope.path}</div>
        </li>)}
      </ul>
      {report.groups.length > 0 ? <>
        <p className="hint">Освобождаемое место не подтверждено.</p>
        <p className="hint">На другом диске или машине может быть резервная копия.
          Сначала проверьте, где рабочая версия: выборка не показывает, какой файл сейчас используется или новее.</p>
        <ul className="rows" aria-label="Группы равных файлов">{report.groups.map(({ bytes_per_file, can_plan, members }) =>
          <li key={JSON.stringify(members)} className="disk-candidate-path">
            <strong>Файлов: {members.length} · {bytes_per_file.toLocaleString("ru-RU")} байт каждый</strong>
            <ul className="disk-copy-members">{members.map(({ host, paths }) =>
              <li key={JSON.stringify([host, paths])}>
                <span>{machineName(host)}</span>
                {paths.map(path => <div className="row-sub" key={path}>{path}</div>)}
                {paths.length > 1 && <span className="hint">Жёсткие ссылки на один файл</span>}
              </li>)}</ul>
            {can_plan && members.every(member => member.host === host && member.paths.length === 1)
              ? <MarkCopies members={members} marks={marks} />
              : <p className="hint">Группа только для сравнения: один диск и отсутствие жёстких ссылок не подтверждены.</p>}
          </li>)}
        </ul>
      </> : <p className="hint">{report.scopes.every(scope => scope.status === "unavailable")
        ? "Ни одну папку не удалось проверить." : "В проверенной выборке копий не найдено."}</p>}
    </>}
  </section>;
}
