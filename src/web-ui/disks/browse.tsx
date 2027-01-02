import * as React from "react";
import { DecisionPicker, type Marks } from "./review.js";
import { DiskCopies } from "./copies.js";
import { copyLabels, type CopyNavigation } from "./copies-model.js";
import { resolveEntry, type ReadTarget } from "./location.js";
import { type createApi } from "../codex-navigation.js";
import {
  type DiskItem, type Group, type Machine, type Level, type Measured,
  appendFolderPage, coverageWarnings, diskProblem, diskUrl, idle, oldestAge, KINDS, kindOf, listAction, mapItems, nameOf, parentOf, rectangles, share, size, sortedItems,
} from "./model.js";

export type RequestDisk = ReturnType<typeof createApi>;

export function SnapshotFigures({ measured, folderGib }: { measured: Measured; folderGib?: number }) {
  return <div className="tiles disk-figures">
    <div className="tile"><span>Свободно</span><strong>{measured.free_bytes == null ? "Нет данных"
      : measured.free_bytes === 0 ? "0 ГиБ" : size(measured.free_bytes / 2 ** 30)}</strong></div>
    <div className="tile"><span>Размер папки</span><strong>{folderGib == null ? "Нет данных" : size(folderGib)}</strong></div>
    <div className="tile"><span>Снимок завершён</span><strong>{measured.hours_ago < 1 ? "Меньше часа назад" : `${measured.hours_ago} ч назад`}</strong>
      {oldestAge(measured) && <small>Старейшие данные: {oldestAge(measured)} назад</small>}</div>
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

type ReadIssue = { target: ReadTarget; message: string; base?: Level };

export function DiskBrowser({ host, measured, groups, request, marks, copiesView, jump }: {
  host: Machine; measured: Measured; groups: Group[]; request: RequestDisk; marks: Marks;
  copiesView: CopyNavigation; jump?: ReadTarget;
}) {
  const root = measured.root;
  const [level, setLevel] = React.useState<Level>();
  const [selected, setSelected] = React.useState<string>();
  const [issue, setIssue] = React.useState<ReadIssue>();
  const [restarted, setRestarted] = React.useState(false);
  const [missingEntry, setMissingEntry] = React.useState<string>();
  const [pending, setPending] = React.useState(false);
  const active = React.useRef<AbortController | null>(null);
  const focusNext = React.useRef(false);
  const list = React.useRef<HTMLElement>(null);
  const buttons = React.useRef(new Map<string, HTMLButtonElement>());

  const read = React.useCallback((target: ReadTarget, base?: Level) => {
    active.current?.abort();
    const controller = new AbortController();
    active.current = controller;
    setIssue(undefined);
    setRestarted(false);
    setMissingEntry(undefined);
    setPending(true);
    void request<Level>(diskUrl(host, target.path, base?.folder.next_cursor ?? undefined), { signal: controller.signal }).then(data => {
      if (controller.signal.aborted) return;
      const folder = base ? appendFolderPage(base.folder, data.folder) : data.folder;
      focusNext.current = !base && target.focusList === true;
      const entry = target.entry && resolveEntry(folder.children, target.entry);
      setMissingEntry(entry?.missing);
      setLevel({ ...data, folder });
      if (!base || entry?.selected) setSelected(entry?.selected ?? target.select);
    }).catch(async error => {
      if (controller.signal.aborted) return;
      if (base && error instanceof Error && error.message === "disk_snapshot_changed") {
        // Never append to an obsolete generation. Restart once from the first
        // page; another failure is shown normally rather than retried forever.
        setLevel(undefined);
        setSelected(undefined);
        try {
          const fresh = await request<Level>(diskUrl(host, target.path), { signal: controller.signal });
          if (controller.signal.aborted) return;
          const entry = target.entry && resolveEntry(fresh.folder.children, target.entry);
          setLevel(fresh);
          setSelected(entry?.selected ?? target.select);
          setMissingEntry(entry?.missing);
          setRestarted(true);
        } catch (restartError) {
          if (!controller.signal.aborted) setIssue({ target, message: diskProblem(restartError) });
        }
      } else {
        setIssue({ target, base, message: diskProblem(error) });
      }
    }).finally(() => {
      if (!controller.signal.aborted) setPending(false);
    });
  }, [host, request]);

  React.useEffect(() => {
    read(jump ?? { path: root });
    return () => active.current?.abort();
  }, [read, root, jump]);

  const folder = level?.folder;
  const items = React.useMemo(() => folder ? sortedItems(folder) : [], [folder]);
  const copies = React.useMemo(() => copyLabels(copiesView.report, host, items), [copiesView.report, host, items]);
  React.useLayoutEffect(() => {
    if (!focusNext.current) return;
    focusNext.current = false;
    const path = missingEntry ? undefined : (selected ?? items[0]?.path);
    const target = path !== undefined ? buttons.current.get(path) : undefined;
    (target ?? list.current)?.focus();
  }, [items, missingEntry, selected]);

  const path = folder?.path ?? root;
  const up = parentOf(path, root), choice = items.find(item => item.path === selected);
  const goUp = (focusList = false) => { if (!pending && up) read({ path: up, select: path, focusList }); };
  const open = (item: DiskItem | undefined, focusList = false) => {
    if (!pending && item && item.dir !== false && copies.get(item.path) !== "Копия") {
      read({ path: item.path, focusList });
    }
  };

  return <>
    <SnapshotFigures measured={level?.measured ?? measured} folderGib={folder?.gib} />
    {coverageWarnings(level?.measured ?? measured).map(warning =>
      <p key={warning} className="notice wait">{warning}</p>)}
    <div className="disk-folder-bar">
      <button className="btn" type="button" disabled={!up || pending} onClick={() => goUp()}>На уровень выше</button>
      <span className="disk-current-path" title={path}>{path}</span>
      <button className="btn" type="button" disabled={!choice || choice.dir === false || copies.get(choice.path) === "Копия" || pending}
        onClick={() => open(choice)}>Открыть папку</button>
      {choice && !pending && <DecisionPicker path={choice.path} marks={marks} measured={{ root: level?.measured.root ?? root, gib: choice.gib }} />}
    </div>
    {pending && <p className="hint" role="status">Читаем снимок…</p>}
    {restarted && <p className="notice wait" role="status">Снимок изменился. Открыта первая страница нового снимка.</p>}
    {issue && <div className="notice bad" role="alert">{issue.message}{" "}
      <button className="btn" type="button" onClick={() => read(issue.target, issue.base)}>{issue.base ? "Повторить страницу" : "Повторить"}</button>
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
        {missingEntry && <p className="notice wait" role="status">{folder.next_cursor != null
          ? "Путь не найден на загруженных страницах. Загрузите ещё." : missingEntry}</p>}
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
        {folder.next_cursor != null && <button className="btn" type="button" disabled={pending}
          onClick={() => read({ path, entry: jump?.path === path ? jump.entry : undefined }, level)}>
          Загрузить ещё
        </button>}
        {folder.next_cursor == null && (folder.pagination === "legacy_unavailable"
          || (folder.pagination == null && folder.children.length === 80 && folder.other_gib > 0)) &&
          <p className="hint">Старый снимок: следующие страницы недоступны.</p>}
      </section>
      <DiskMap items={items} groups={groups} other={folder.other_gib} selected={selected} copies={copies} select={next => {
        setSelected(next);
        if (matchMedia("(min-width: 801px)").matches) buttons.current.get(next)?.scrollIntoView({ block: "nearest" });
      }} />
    </div>}
    {(folder || copiesView.report || copiesView.pinnedScope) && <DiskCopies {...copiesView} host={host} path={folder?.path} items={items}
      request={request} marks={marks} opening={pending} />}
  </>;
}
