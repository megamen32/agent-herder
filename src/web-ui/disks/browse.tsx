import * as React from "react";
import { DecisionPicker, type Marks } from "./review.js";
import { DiskCopies } from "./copies.js";
import { copyLabels, fileInLevel, type CopyReport } from "./copies-model.js";
import { type createApi } from "../codex-navigation.js";
import {
  type DiskItem, type Group, type Machine, type Level, type Measured,
  diskProblem, diskUrl, idle, KINDS, kindOf, listAction, mapItems, nameOf, parentOf, rectangles, share, size, sortedItems,
} from "./model.js";

export type RequestDisk = ReturnType<typeof createApi>;

export function SnapshotFigures({ measured, folderGib }: { measured: Measured; folderGib?: number }) {
  return <div className="tiles disk-figures">
    <div className="tile"><span>Свободно</span><strong>{measured.free_bytes == null ? "Нет данных"
      : measured.free_bytes === 0 ? "0 ГиБ" : size(measured.free_bytes / 2 ** 30)}</strong></div>
    <div className="tile"><span>Размер папки</span><strong>{folderGib == null ? "Нет данных" : size(folderGib)}</strong></div>
    <div className="tile"><span>Снимок</span><strong>{measured.hours_ago < 1 ? "Меньше часа назад" : `${measured.hours_ago} ч назад`}</strong></div>
  </div>;
}

function DiskMap({ items, groups, other, selected, copies, select }: {
  items: DiskItem[]; groups: Group[]; other: number; selected?: string; copies: ReadonlyMap<string, string>; select: (path: string) => void;
}) {
  const boxes = rectangles(mapItems(items, other, groups).sort((a, b) => b.gib - a.gib));
  const legend = [...new Set(boxes.map(box => box.kind))];
  const selectedInRemainder = selected !== undefined && !boxes.some(box => box.item?.path === selected);
  return <section className="card disk-map-card" aria-label="Карта размеров">
    <h2 className="section-title">Карта размеров</h2>
    {!boxes.length ? <p className="empty">Нет размеров для карты.</p> : <>
      <div className="disk-map">
        {boxes.map(({ x, y, width, height, item, kind, gib }) => {
          const style = { left: `${x}%`, top: `${100 * y / 72}%`, width: `${width}%`, height: `${100 * height / 72}%` };
          const copy = item && copies.get(item.path);
          const label = `${item ? nameOf(item.path) : KINDS[kind][0]} · ${size(gib)}${copy ? ` · ${copy}` : ""}`;
          const interactive = item && width >= 18 && height >= 12;
          return interactive ? <button type="button" className={`disk-block disk-${kind}`} style={style} key={item.path}
            aria-label={label} aria-pressed={selected === item.path} title={label} onClick={() => select(item.path)}>
            {width > 13 && height > 9 && <span>{nameOf(item.path)}</span>}
            {width > 16 && height > 14 && <small>{size(gib)}{copy && ` · ${copy}`}</small>}
          </button> : <div className={`disk-block disk-${kind}`} title={label} style={style} key={item?.path ?? "other"}
            data-selected={item ? item.path === selected : selectedInRemainder}
            aria-label={label} role="img">
            {width > 16 && height > 9 && <span>{item ? nameOf(item.path) : "Остальное"}{copy && ` · ${copy}`}</span>}
          </div>;
        })}
      </div>
      <ul className="disk-legend" aria-label="Цвета карты">
        {legend.map(kind => <li className={`disk-${kind}`} key={kind}>{KINDS[kind][0]}</li>)}
      </ul>
    </>}
  </section>;
}

type ReadTarget = { path: string; select?: string; focusList?: boolean; copy?: string };
type ReadIssue = { target: ReadTarget; message: string };

export function DiskBrowser({ host, measured, groups, request, marks }: {
  host: Machine; measured: Measured; groups: Group[]; request: RequestDisk; marks: Marks;
}) {
  const root = measured.root;
  const [level, setLevel] = React.useState<Level>();
  const [copyReport, setCopyReport] = React.useState<CopyReport>();
  const [selected, setSelected] = React.useState<string>();
  const [issue, setIssue] = React.useState<ReadIssue>();
  const [missingCopy, setMissingCopy] = React.useState(false);
  const [pending, setPending] = React.useState(false);
  const active = React.useRef<AbortController | null>(null);
  const focusNext = React.useRef(false);
  const list = React.useRef<HTMLElement>(null);
  const buttons = React.useRef(new Map<string, HTMLButtonElement>());

  const read = React.useCallback((target: ReadTarget) => {
    active.current?.abort();
    const controller = new AbortController();
    active.current = controller;
    setIssue(undefined);
    setMissingCopy(false);
    setPending(true);
    void request<Level>(diskUrl(host, target.path), { signal: controller.signal }).then(data => {
      if (controller.signal.aborted) return;
      focusNext.current = target.focusList === true;
      const file = target.copy === undefined ? undefined : fileInLevel(data.folder.children, target.copy);
      setMissingCopy(target.copy !== undefined && !file);
      setLevel(data);
      setSelected(file?.path ?? target.select);
    }).catch(error => {
      if (!controller.signal.aborted) setIssue({ target, message: diskProblem(error) });
    }).finally(() => {
      if (!controller.signal.aborted) setPending(false);
    });
  }, [host, request]);

  React.useEffect(() => {
    read({ path: root });
    return () => active.current?.abort();
  }, [read, root]);

  const folder = level?.folder;
  const items = React.useMemo(() => folder ? sortedItems(folder) : [], [folder]);
  const copies = React.useMemo(() => copyLabels(copyReport, host, items), [copyReport, host, items]);
  React.useLayoutEffect(() => {
    if (!focusNext.current) return;
    focusNext.current = false;
    const path = missingCopy ? undefined : (selected ?? items[0]?.path);
    const target = path !== undefined ? buttons.current.get(path) : undefined;
    (target ?? list.current)?.focus();
  }, [items, missingCopy, selected]);

  const path = folder?.path ?? root;
  const up = parentOf(path, root), choice = items.find(item => item.path === selected);
  const goUp = (focusList = false) => { if (!pending && up) read({ path: up, select: path, focusList }); };
  const open = (item: DiskItem | undefined, focusList = false) => {
    if (!pending && item && item.dir !== false) read({ path: item.path, focusList });
  };

  const showFile = (parent: string, file: string) => {
    if (pending) return;
    if (parent !== path) {
      read({ path: parent, copy: file, focusList: true });
    } else {
      const match = fileInLevel(items, file);
      setIssue(undefined);
      setMissingCopy(!match);
      setSelected(match?.path);
      (match ? buttons.current.get(match.path) : list.current)?.focus();
    }
  };

  return <>
    <SnapshotFigures measured={level?.measured ?? measured} folderGib={folder?.gib} />
    {(level?.measured ?? measured).unreadable_folders > 0 &&
      <p className="notice wait">Некоторые папки не удалось прочитать. Их размер мог не попасть в снимок.</p>}
    <div className="disk-folder-bar">
      <button className="btn" type="button" disabled={!up || pending} onClick={() => goUp()}>На уровень выше</button>
      <span className="disk-current-path" title={path}>{path}</span>
      <button className="btn" type="button" disabled={!choice || choice.dir === false || pending}
        onClick={() => open(choice)}>Открыть папку</button>
      {choice && !pending && <DecisionPicker path={choice.path} marks={marks} />}
    </div>
    {pending && <p className="hint" role="status">Читаем снимок…</p>}
    {issue && <div className="notice bad" role="alert">{issue.message}{" "}
      <button className="btn" type="button" onClick={() => read(issue.target)}>Повторить</button>
    </div>}
    {folder && <div className="disk-panels">
      <section ref={list} tabIndex={0} className="card disk-list-card" aria-label="Содержимое папки"
        aria-keyshortcuts="ArrowUp ArrowDown ArrowRight ArrowLeft" onKeyDown={event => {
          if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
          const action = listAction(event.key, items, selected);
          if (!action) return;
          event.preventDefault();
          if ("focus" in action) {
            setSelected(action.focus);
            buttons.current.get(action.focus)?.focus();
          } else if ("open" in action) {
            open(items.find(item => item.path === action.open), true);
          } else {
            goUp(true);
          }
        }}>
        <h2 className="section-title">Содержимое папки</h2>
        <p className="hint disk-keyboard">↑ ↓ выбор · → открыть · ← вернуться</p>
        <p className="hint">Доля от размера папки. Время — с последнего изменения, не с открытия.</p>
        {missingCopy && <p className="notice wait" role="status">В этой папке файла нет в снимке.</p>}
        {items.length > 0 ? <ul className="rows disk-list">
          {items.map(item => {
            const kind = kindOf(item.path, groups), percent = share(item.gib, folder.gib);
            const copy = copies.get(item.path);
            return <li key={item.path}><button type="button"
              ref={element => { if (element) buttons.current.set(item.path, element); else buttons.current.delete(item.path); }}
              className={`disk-row disk-${kind}`} aria-pressed={selected === item.path}
              title={item.path} onFocus={() => setSelected(item.path)} onClick={() => setSelected(item.path)}
              onDoubleClick={() => open(item)}>
              <span className="row-top"><span className="disk-row-name">{nameOf(item.path)}{copy && ` · ${copy}`}</span><strong>{size(item.gib)}</strong></span>
              <span className="row-sub">
                <span className="disk-share" aria-hidden="true"><span style={{ width: `${percent}%` }} /></span>
                <span>{percent > 0 && percent < 1 ? "< 1" : Math.round(percent)} %</span>
                <span>{idle(item.idle_days)}</span>
              </span>
            </button></li>;
          })}
        </ul> : <p className="empty">В снимке нет отдельных записей внутри этой папки.</p>}
      </section>
      <DiskMap items={items} groups={groups} other={folder.other_gib} selected={selected} copies={copies} select={next => {
        setSelected(next);
        if (matchMedia("(min-width: 801px)").matches) buttons.current.get(next)?.scrollIntoView({ block: "nearest" });
      }} />
    </div>}
    {folder && <DiskCopies host={host} path={folder.path} root={root} items={items} request={request} marks={marks}
      report={copyReport} onReport={setCopyReport} opening={pending} showFile={showFile} />}
  </>;
}
