import * as React from "react";
import type { RequestDisk } from "./browse.js";
import type { Marks } from "./review.js";
import { MACHINES, type DiskItem, type Machine } from "./model.js";
import { copyScopes, newestCopy, type CopyGroup, type CopyNavigation, type CopyReport, type Scope, type ScopeStatus } from "./copies-model.js";
import { comparablePath } from "./location.js";

const statusLabel: Record<ScopeStatus, string> = {
  complete: "Выборка проверена", partial: "Проверено не всё", unavailable: "Недоступно",
};

const machineName = (host: Machine) => MACHINES.find(machine => machine.id === host)?.label ?? host;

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

export function DiskCopies({
  host, path, items = [], request, marks, report, onReport, opening, showCopy, pinnedScope, onPinScope,
}: CopyNavigation & {
  host: Machine; path?: string; items?: DiskItem[]; request: RequestDisk; marks: Marks; opening?: boolean;
}) {
  const [comparisonHost, setComparisonHost] = React.useState(host);
  const [comparisonPath, setComparisonPath] = React.useState("");
  const [issue, setIssue] = React.useState<string>();
  const [pending, setPending] = React.useState(false);
  const active = React.useRef<AbortController | null>(null);
  const current: Scope | undefined = path ? { host, path } : undefined;
  const canPin = !!copyScopes(current);
  const canComparePinned = !!copyScopes(current, pinnedScope);
  React.useEffect(() => () => active.current?.abort(), []);

  function pin(scope: Scope | undefined) {
    setIssue(undefined);
    onPinScope(scope);
  }

  async function search(event: React.FormEvent) {
    event.preventDefault();
    if (active.current || opening || !canPin) return;
    const scopes = copyScopes(current, pinnedScope
      ?? (comparisonPath ? { host: comparisonHost, path: comparisonPath } : undefined));
    if (!scopes) {
      setIssue("Укажите другой абсолютный путь к папке, не корень диска.");
      return;
    }
    const controller = new AbortController();
    active.current = controller;
    setIssue(undefined);
    onReport(undefined);
    setPending(true);
    try {
      const result = await request<CopyReport>("/api/disks/copies", {
        method: "POST", body: JSON.stringify({ scopes }),
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]),
      });
      if (controller.signal.aborted) return;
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
    <p className="hint">Сравниваем содержимое до 100 файлов в каждой папке. Это не проверка целых папок.</p>
    {pinnedScope && <div className="notice" role="group" aria-label="Выбранная папка для сравнения">
      <strong>Папка для сравнения: {machineName(pinnedScope.host)}</strong>
      <p className="disk-candidate-path">{pinnedScope.path}</p>
      <button className="btn" type="button" disabled={pending} onClick={() => pin(undefined)}>Снять выбор папки</button>
    </div>}
    {pinnedScope && !canComparePinned && <p className="hint">Откройте другую папку для сравнения.</p>}
    {!pinnedScope && path === "/" && <p className="hint">Откройте папку внутри диска, чтобы искать копии.</p>}
    {(canPin || pinnedScope) && <form className="disk-copy-form" onSubmit={event => void search(event)}>
      {!pinnedScope && <>
        <button className="btn" type="button" disabled={pending || opening} onClick={() => pin(current)}>Запомнить эту папку</button>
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
      </>}
      <button className="btn" type="submit" disabled={pending || opening || !canComparePinned}>
        {pending ? "Сравниваем…" : pinnedScope ? "Сравнить копии файлов" : "Найти копии"}
      </button>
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
          Перед очисткой проверьте, где рабочий файл. Текущее использование не проверялось.</p>
        <ul className="rows" aria-label="Группы равных файлов">{report.groups.map(group => {
          const { bytes_per_file, can_plan, members } = group;
          const newest = newestCopy(group, host, items);
          return <li key={JSON.stringify(members)} className="disk-candidate-path">
            <strong>Файлов: {members.length} · {bytes_per_file.toLocaleString("ru-RU")} байт каждый</strong>
            <ul className="disk-copy-members">{members.map(({ host: memberHost, paths }) =>
              <li key={JSON.stringify([memberHost, paths])}>
                <span>{machineName(memberHost)}</span>
                {paths.map(file => <div className="row-sub disk-copy-location" key={file}>
                  <span>{file}{memberHost === host && newest === file && " · Изменён позже остальных по снимку"}</span>
                  {comparablePath(file) && <button className="btn" type="button" disabled={opening || pending}
                    aria-label={`Показать в списке: ${file}${memberHost === host ? "" : `, ${machineName(memberHost)}`}`}
                    onClick={() => showCopy({ host: memberHost, path: file })}>Показать в списке</button>}
                </div>)}
                {paths.length > 1 && <span className="hint">Жёсткие ссылки на один файл</span>}
              </li>)}</ul>
            {path && can_plan && members.every(member => member.host === host && member.paths.length === 1)
              ? <>
                {newest && <p className="hint">Если это рабочий файл, оставьте его. Решение за вами.</p>}
                <MarkCopies members={members} marks={marks} />
              </>
              : <p className="hint">Группа только для сравнения: возможно, это резервные копии или файлы с общими ссылками.</p>}
          </li>;
        })}</ul>
      </> : <p className="hint">{report.scopes.every(scope => scope.status === "unavailable")
        ? "Ни одну папку не удалось проверить." : "В проверенной выборке копий не найдено."}</p>}
    </>}
  </section>;
}
