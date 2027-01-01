import * as React from "react";
import { type Disk, type Inventory, type Machine, MACHINES, KINDS, candidateKind, diskProblem, diskUrl, nameOf, size } from "./model.js";
import { DiskBrowser, type RequestDisk } from "./browse.js";
import { DiskReview, type Marks } from "./review.js";
import { DiskCopies } from "./copies.js";
import { DiskWarnings } from "./snapshot-warnings.js";
import { type CopyNavigation, type CopyReport, type Scope } from "./copies-model.js";
import { snapshotDestination, type DiskLocation } from "./location.js";
import "./disks.css";

function Candidates({ disk }: { disk: Disk }) {
  const groups = disk.rubbish?.groups ?? [];
  if (!groups.length) return null;
  return <details className="card disk-candidates">
    <summary className="section-title">Что стоит проверить</summary>
    <p className="hint">Это подсказки из снимка, а не список на удаление.</p>
    <ul className="rows">
      {groups.flatMap(group => group.items.map(item => {
        const [kind, advice] = KINDS[candidateKind(group.kind)];
        return <li key={`${group.kind}:${item.path}`}>
          <div className="row-top"><span title={item.path}>{nameOf(item.path)}</span><strong>{size(item.gib)}</strong></div>
          <div className="row-sub">{kind}. {advice || "Проверьте, нужен ли этот файл или папка."}</div>
          <div className="row-sub disk-candidate-path">{item.path}</div>
        </li>;
      }))}
    </ul>
  </details>;
}

function MachineDisks({ host, request, marks, copiesView, location, clearLocation }: {
  host: Machine; request: RequestDisk; marks: Marks; copiesView: CopyNavigation;
  location?: DiskLocation; clearLocation: () => void;
}) {
  const diskId = React.useId();
  const [inventory, setInventory] = React.useState<Inventory>();
  const [chosenRoot, setRoot] = React.useState<string>();
  const [issue, setIssue] = React.useState<string>();
  const [attempt, retry] = React.useReducer(n => n + 1, 0);
  React.useEffect(() => {
    const controller = new AbortController();
    setIssue(undefined);
    void request<Inventory>(diskUrl(host), { signal: controller.signal }).then(data => {
      if (controller.signal.aborted) return;
      setInventory(data);
    }).catch(error => {
      if (!controller.signal.aborted) setIssue(diskProblem(error));
    });
    return () => controller.abort();
  }, [host, request, attempt]);
  const jump = React.useMemo(() => location && inventory
    ? snapshotDestination(location, host, inventory.disks) : undefined, [location, host, inventory]);
  const savedCopies = (copiesView.report || copiesView.pinnedScope) && <DiskCopies {...copiesView} host={host} request={request} marks={marks} />;
  if (issue) return <>
    <div className="notice wait" role="status">{issue}{" "}
      <button className="btn" type="button" onClick={retry}>Повторить</button>
    </div>
    {savedCopies}
  </>;
  if (!inventory) return <p className="hint" role="status">Читаем снимок…</p>;
  if (!inventory.disks.some(disk => disk.measured)) return <>
    <p className="empty" role="status">Для этой машины пока нет данных о размерах папок.</p>
    {savedCopies}
  </>;
  const root = jump?.root ?? chosenRoot ?? inventory.disks.find(disk => disk.measured)?.measured?.root;
  const disk = inventory.disks.find(disk => (disk.measured?.root ?? disk.root) === root);
  return <>
    {location && !jump && <p className="notice wait" role="status">{location.kind === "copy" ? "Нет снимка диска с этой копией." : "Нет снимка диска с предложенным путём."}</p>}
    {inventory.disks.length > 1 && <div className="field disk-picker">
      <label htmlFor={diskId}>Диск</label>
      <select id={diskId} value={root} onChange={event => {
        setRoot(event.target.value);
        clearLocation();
      }}>
        {inventory.disks.map(disk => {
          const path = disk.measured?.root ?? disk.root;
          return <option value={path} key={path}>{path}{!disk.measured && " — нет снимка"}</option>;
        })}
      </select>
    </div>}
    {disk?.measured ? <>
      <DiskWarnings rubbish={disk.rubbish} />
      <DiskBrowser key={root} host={host} measured={disk.measured} groups={disk.rubbish?.groups ?? []}
        request={request} marks={marks} copiesView={copiesView} jump={jump} />
      <Candidates disk={disk} />
    </> : <><p className="empty">У этого диска пока нет снимка.</p>{savedCopies}</>}
  </>;
}

export function DisksPage({ request }: { request: RequestDisk }) {
  const machineId = React.useId();
  const [view, setView] = React.useState<{ host: Machine; visited: Machine[]; location?: DiskLocation }>({
    host: "server-100", visited: ["server-100"],
  });
  const [report, setReport] = React.useState<CopyReport>();
  const [pinnedScope, setPinnedScope] = React.useState<Scope>();
  const { host, visited, location } = view;
  function visit(next: Machine, location?: DiskLocation) {
    setView(current => ({ host: next, location, visited: current.visited.includes(next)
      ? current.visited : [...current.visited, next] }));
  }
  const copiesView: CopyNavigation = {
    report, onReport: setReport, pinnedScope, onPinScope: setPinnedScope,
    showCopy: member => visit(member.host, { ...member, kind: "copy" }),
  };
  return <div className="disk-page">
    <div className="disk-controls">
      <div className="field disk-picker">
        <label htmlFor={machineId}>Машина</label>
        <select id={machineId} value={host} onChange={event => {
          const machine = MACHINES.find(machine => machine.id === event.target.value);
          if (machine) visit(machine.id);
        }}>
          {MACHINES.map(machine => <option value={machine.id} key={machine.id}>{machine.label}</option>)}
        </select>
      </div>
      <p className="hint">Удаление файлов пока недоступно. Отметки не меняют файлы.</p>
    </div>
    {visited.map(machine => <DiskReview key={machine} host={machine} request={request} visible={host === machine}
      showProposal={path => visit(machine, { host: machine, path, kind: "proposal" })}
      browse={marks => <MachineDisks host={machine} request={request} marks={marks} copiesView={copiesView}
        location={location?.host === machine ? location : undefined} clearLocation={() => visit(machine)} />} />)}
  </div>;
}
