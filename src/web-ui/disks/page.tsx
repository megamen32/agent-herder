import * as React from "react";
import { type Disk, type Inventory, type Machine, MACHINES, KINDS, candidateKind, diskProblem, diskUrl, nameOf, size } from "./model.js";
import { DiskBrowser, type RequestDisk } from "./browse.js";
import { DiskReview } from "./review.js";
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

function MachineDisks({ host, request }: { host: Machine; request: RequestDisk }) {
  const [inventory, setInventory] = React.useState<Inventory>();
  const [root, setRoot] = React.useState<string>();
  const [issue, setIssue] = React.useState<string>();
  const [attempt, retry] = React.useReducer(n => n + 1, 0);
  React.useEffect(() => {
    const controller = new AbortController();
    setIssue(undefined);
    void request<Inventory>(diskUrl(host), { signal: controller.signal }).then(data => {
      if (controller.signal.aborted) return;
      setInventory(data);
      const measured = data.disks.find(disk => disk.measured)?.measured;
      setRoot(measured?.root);
    }).catch(error => {
      if (!controller.signal.aborted) setIssue(diskProblem(error));
    });
    return () => controller.abort();
  }, [host, request, attempt]);
  if (issue) return <div className="notice wait" role="status">{issue}{" "}
    <button className="btn" type="button" onClick={retry}>Повторить</button>
  </div>;
  if (!inventory) return <p className="hint" role="status">Читаем снимок…</p>;
  const disk = inventory.disks.find(disk => (disk.measured?.root ?? disk.root) === root);
  return <>
    {inventory.disks.length > 1 && <label className="field disk-picker">Диск
      <select value={root} onChange={event => setRoot(event.target.value)}>
        {inventory.disks.map(disk => {
          const path = disk.measured?.root ?? disk.root;
          return <option value={path} key={path}>{path}{!disk.measured && " — нет снимка"}</option>;
        })}
      </select>
    </label>}
    {disk?.measured ? <>
      <DiskBrowser key={root} host={host} measured={disk.measured} groups={disk.rubbish?.groups ?? []} request={request} />
      <Candidates disk={disk} />
    </> : <p className="empty">У этого диска пока нет снимка.</p>}
  </>;
}

export function DisksPage({ request }: { request: RequestDisk }) {
  const [host, setHost] = React.useState<Machine>("server-100");
  return <div className="disk-page">
    <div className="disk-controls">
      <label className="field disk-picker">Машина
        <select value={host} onChange={event => {
          const machine = MACHINES.find(machine => machine.id === event.target.value);
          if (machine) setHost(machine.id);
        }}>
          {MACHINES.map(machine => <option value={machine.id} key={machine.id}>{machine.label}</option>)}
        </select>
      </label>
      <span className="state wait">Без удаления</span>
    </div>
    <MachineDisks key={`disks:${host}`} host={host} request={request} />
    <DiskReview key={`review:${host}`} host={host} request={request} />
    <details className="card disk-candidates">
      <summary className="section-title">Копии и очистка</summary>
      <p className="hint">Снимок пока не подтверждает, какие файлы или папки одинаковы. Копии могут быть резервными.
        Удалить или перенести что-либо с этой страницы нельзя.</p>
    </details>
  </div>;
}
