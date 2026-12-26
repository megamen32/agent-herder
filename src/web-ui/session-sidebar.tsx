import * as React from 'react';
import {createPortal} from 'react-dom';
import {readSessionPinState, sessionPinKey, sessionPinStorage, toggleSessionPin, pinStorageKey, sidebarContext, type SidebarSession} from './session-pins.js';
import {relativeTimeRu, resolveSessionDeepLink, sessionTurnLinkFromHash, sessionKey as keyOf} from './session-list.js';
import {activeStatus, isConfirmedActive, type ActiveActivityRow} from './active-activity.js';
import type {SessionListEntry, SessionListSession, SessionListSettings, SessionListSort} from './session-list.js';
import {draftKey} from './composer-queue.js';
import {SessionQuickFilters, type SessionStatusFilter, type SessionQuickFilterCounts} from './session-list-quick-filters.js';
import {SESSION_LIST_SHOW_COMPLETED_ARIA, SESSION_LIST_SHOW_COMPLETED_HINT, SESSION_LIST_SHOW_COMPLETED_LABEL} from './session-list-preferences.js';
import {RescanButton} from './rescan-button.js';
import type {ViewCacheSettings} from './fleet/view-cache.js';
import {dotDisplayActivity, dotDisplayLabel} from './fleet/RemoteSessionView.js';
import {SessionWorkTarget, type WorkTargetHost} from './session-work-target.js';
import {cleanSessionTitle, statusLabel, statusClass, formatLoadTiming} from './session-activity-panel.js';
import type {PanelLayout} from './ui-layout.js';
import type {MeshAddress} from '../mesh/protocol.js';
import type {ChatPage} from '../web/chat-query.js';
import './session-sidebar.css';

/** Display-only override for an already-listed terminal row with fresh, exact activity proof. */
export function listedActivityStatus(session: SessionListSession, rows: readonly ActiveActivityRow[], nowMs: number): string {
  if (session.status !== 'stopped' && session.status !== 'completed') return session.status;
  const host = (typeof session.hostId === 'string' ? session.hostId : '').toLowerCase();
  if (!host || !Number.isFinite(nowMs)) return session.status;
  const matches = rows.filter(row => {
    if (!isConfirmedActive(row) || (typeof row.runtimeHostId === 'string' ? row.runtimeHostId : '').toLowerCase() !== host
        || row.harness !== session.harness || row.id !== session.id) return false;
    const observed = Date.parse(row.activity?.observedAt ?? '');
    const expires = Date.parse(row.activity?.expiresAt ?? '');
    return Number.isFinite(observed) && observed <= nowMs && Number.isFinite(expires) && expires > nowMs;
  });
  const only = matches.length === 1 ? matches[0] : undefined;
  return only ? activeStatus(only) : session.status;
}

export function sessionAddress(key: string, hostId?: string, turn?: string) {
  const query = new URLSearchParams();
  if (hostId) query.set('hostId',hostId);
  if (turn) query.set('turn',turn);
  return `#/session/${encodeURIComponent(key)}${query.size ? '?' + query : ''}`;
}

export function selectedTurn(hash:string, key?:string, hostId?:string) {
  const linked=sessionTurnLinkFromHash(hash), previous=restoreAddress(hash);
  return linked && linked.sessionKey===key && !(previous.hostId && hostId && previous.hostId!==hostId) ? linked.turnId : undefined;
}

export function resolveAddressLink(key:string, hostId:string|undefined, addresses:Parameters<typeof resolveSessionDeepLink>[1], local:string, complete:boolean, sessions:Parameters<typeof resolveSessionDeepLink>[4]) {
  // Host-qualified panel links use the exact server-verified detail route.
  if (hostId && !key.startsWith('mesh:') && /^[^:\x00-\x1f\x7f]+:[^\x00-\x1f\x7f]+$/.test(key)) return {kind:'local' as const,key};
  return resolveSessionDeepLink(key,addresses,local,complete,sessions);
}

export function restoreAddress(hash: string, stored?: string | null) {
  const source = sessionTurnLinkFromHash(hash) ? hash : stored ?? '';
  const key = sessionTurnLinkFromHash(source)?.sessionKey;
  if (!key) return {key: source && !source.startsWith('#') ? source : undefined, hostId: undefined};
  const hostId = new URLSearchParams(source.split('?')[1] ?? '').get('hostId');
  return {key, hostId: hostId || undefined};
}

/**
 * The machine labels the owner knows. A bare "100" says nothing about which
 * machine it is, so every machine is named in words.
 */
const machineLabels: Record<string, string> = {
  'roomhacker-server-100':'Сервер 100', 'server-100':'Сервер 100',
  'roomhacker-server-44':'Сервер 44', 'server-44':'Сервер 44',
  'roomhacker-server-88':'Сервер 88', 'server-88':'Сервер 88',
  'mac-m1':'Mac M1', 'roomhacker-mac-m1':'Mac M1',
  'mac-mini':'Mac Mini', 'roomhacker-mac-mini':'Mac Mini',
};

/** The machine a session runs on, named the way the owner names it. */
export function machineName(hostId?: string, hostLabel?: string): string {
  if (!hostId) return 'Машина не подтверждена';
  const known = machineLabels[hostId.toLowerCase()];
  if (known) return known;
  return hostLabel || hostId;
}

export function useSessionPins(scope: string) {
  const [state, setState] = React.useState<{scope:string; keys:string[]}>({scope:'', keys:[]});
  const [error, setError] = React.useState('');
  React.useEffect(() => {
    setError('');
    const load = () => {
      const read = readSessionPinState(scope ? sessionPinStorage(() => window.localStorage) : null, scope);
      setState({scope, keys:read.keys});
      if (read.failed) setError('Не удалось прочитать закрепления в этом браузере.');
    };
    load();
    const changed = (event: StorageEvent) => {if (event.key === pinStorageKey(scope) || event.key === null) load();};
    window.addEventListener('storage', changed);
    return () => window.removeEventListener('storage', changed);
  }, [scope]);
  return {pins: state.scope === scope ? state.keys : [], error, toggle: (key: string) => {
    const next = toggleSessionPin(sessionPinStorage(() => window.localStorage), scope, key);
    if (next === null) {setError('Не удалось сохранить закрепление в этом браузере.'); return;}
    setState({scope, keys:next}); setError('');
  }};
}

export function SessionSidebarRow({session, title, selected, pinned, canPin, canMoveToProject, statusClass, statusOverride, autopilotOn, activityRows = [], activityNowMs = Number.NaN, onSelect, onPin, onMoveToProject}: {
  session:SidebarSession; title:string; selected:boolean; pinned:boolean; canPin:boolean; canMoveToProject?:boolean; statusClass:string; statusOverride?:string; autopilotOn?:boolean; activityRows?:readonly ActiveActivityRow[]; activityNowMs?:number; onSelect:()=>void; onPin:()=>void; onMoveToProject?:()=>void;
}) {
  const root = React.useRef<HTMLDivElement>(null), tooltip = React.useRef<HTMLDivElement>(null);
  const [anchor, setAnchor] = React.useState<{left:number; top:number; right:number} | null>(null);
  const [position, setPosition] = React.useState({left:0, top:0});
  const id = React.useId();
  const displayedStatus = listedActivityStatus(session, activityRows, activityNowMs);
  const displaySession = displayedStatus === session.status ? session : {...session, status: displayedStatus};
  const displayClass = statusOverride !== undefined || displayedStatus === session.status ? statusClass : displayedStatus === 'running' ? 'running' : 'waiting';
  const context = sidebarContext(displaySession, statusOverride);
  const nativeId = !session.remote && typeof session.meta?.nativeSessionId === 'string' ? session.meta.nativeSessionId : session.id;
  const nativeSessionId = nativeId && !nativeId.startsWith('session:') ? nativeId : undefined;
  const machine = machineName(session.hostId, session.hostLabel);
  // Время в строке: три сессии с одинаковым названием без времени неразличимы.
  const when = relativeTimeRu(session.lastActivity);
  const subtitle = `${context.harness} · ${machine}${when ? ` · ${when}` : ''}`;
  const show = () => {
    if (!window.matchMedia('(hover: hover) and (min-width: 901px)').matches) return;
    const rect = root.current?.getBoundingClientRect();
    if (rect) {setPosition({left:rect.right + 8, top:rect.top}); setAnchor({left:rect.left, right:rect.right, top:rect.top});}
  };
  React.useLayoutEffect(() => {
    if (!anchor || !tooltip.current) return;
    const rect = tooltip.current.getBoundingClientRect();
    const left = anchor.right + 8 + rect.width <= window.innerWidth - 12 ? anchor.right + 8 : Math.max(12, anchor.left - rect.width - 8);
    setPosition({left, top:Math.max(12, Math.min(anchor.top, window.innerHeight - rect.height - 12))});
  }, [anchor, title, context.currentCwd, context.launchCwd]);
  React.useEffect(() => {
    if (!anchor) return;
    const hide = () => setAnchor(null);
    window.addEventListener('scroll', hide, true); window.addEventListener('resize', hide);
    return () => {window.removeEventListener('scroll', hide, true); window.removeEventListener('resize', hide);};
  }, [anchor]);
  return <div className={`session-row-actions${pinned ? ' is-pinned' : ''}`} ref={root}
    onMouseEnter={show} onMouseLeave={() => setAnchor(null)} onFocusCapture={show}
    onBlurCapture={event => {if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setAnchor(null);}}
    onKeyDown={event => {if (event.key === 'Escape') {setAnchor(null); event.stopPropagation();}}}>
    <button className={`session-row ${selected ? 'selected' : ''}`} aria-label={`${title}, ${subtitle}, ${context.status}`}
      data-native-session-id={nativeSessionId} data-harness={session.harness}
      data-status={displayedStatus} data-host-id={session.hostId || undefined}
      aria-describedby={anchor ? id : undefined} onClick={onSelect}>
      <span className={`status-dot status-${displayClass}`} aria-hidden="true" />
      <span className="session-copy"><strong>{title}</strong>{autopilotOn && <svg className="session-autopilot-icon" viewBox="0 0 24 24" width="11" height="11" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true" role="img" aria-label="Сессия на автопилоте"><path d="M2 12l9-2 1-7 2 1-1 6 7 3v1l-7-1-2 5-2-1 1-4-7-1z" /></svg>}<small className="session-identity">{subtitle}</small>{context.goal && context.goal !== title ? <small className="session-goal">Цель: {context.goal}</small> : null}</span>
    </button>
    <button type="button" className="session-pin" aria-pressed={pinned} aria-label={`${pinned ? 'Открепить' : 'Закрепить'} сессию: ${title}`}
      disabled={!canPin} title={!canPin ? 'Данные машины и кабинета ещё загружаются' : pinned ? 'Открепить сессию' : 'Закрепить сессию'} onClick={onPin}>
    {canMoveToProject && <button type="button" className="session-move-project" aria-label={`Переместить в проект: ${title}`} title="Переместить в проект" onClick={onMoveToProject}>В проект</button>}
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true"><path d="M8 3h8M9 3v5l-3 3v3h12v-3l-3-3V3M12 14v7" /></svg>
    </button>
    {anchor && createPortal(<div ref={tooltip} id={id} role="tooltip" className="session-context-tooltip" style={position}>
      <strong>{title}</strong><dl>
        <dt>Среда</dt><dd>{context.harness}</dd><dt>Машина</dt><dd>{machine}</dd>
        {context.currentCwd ? <><dt>Проект (CWD)</dt><dd>{context.currentCwd}</dd></> : <><dt>Текущий CWD</dt><dd>Не подтверждён</dd></>}
        {context.launchCwd && context.launchCwd !== context.currentCwd && <><dt>Каталог запуска</dt><dd>{context.launchCwd}</dd></>}
        <dt>Модель</dt><dd>{context.model}</dd><dt>Статус</dt><dd>{context.status}</dd><dt>Обновлено</dt><dd>{context.updated}</dd>
        {context.goal ? <><dt>Цель</dt><dd>{context.goal}</dd></> : null}
        {context.result ? <><dt>Результат</dt><dd>{context.result}</dd></> : null}
      </dl>
    </div>, document.body)}
  </div>;
}

export function EmptyChatActions({ onCreate, onShowAll, filtered }: { onCreate: () => void; onShowAll: () => void; filtered: boolean }) {
  return <div className="empty-chat-actions"><button type="button" className="quiet-button" onClick={onCreate}>Новый чат</button>{filtered && <button type="button" className="quiet-button" onClick={onShowAll}>Показать все чаты</button>}</div>;
}

export function SessionList({ scope,onScope,onClearFilters,onCreate,error,pending,entries, activityRows, pins, pinScope, onPin, pinError, activeKey, activeHost, loading, refreshing, settings, settingsOpen, searchOpen, searchQuery, options, collapsedChildren, onSearchChange, onSettingsChange, onSettingsToggle, onToggleChildren, onSelect, onAdvancedSearch, cacheSettings, onCacheSettings, onCacheClear, directoryStatus, onLoadMore, loadedCount, total, onLoadMoreSessions, quickCounts, quickStatus, onQuickStatusChange, isSessionOnAutopilot, }: {
  entries: SessionListEntry[]; activityRows: readonly ActiveActivityRow[];
  pins:readonly string[]; pinScope:string; onPin:(key:string)=>void; pinError:string;
  activeKey?: string;
  activeHost?: string;
  loading: boolean;
  refreshing: boolean;
  settings: SessionListSettings;
  settingsOpen: boolean;
  searchOpen: boolean;
  searchQuery: string;
  options: { cwds: string[]; projects: string[]; harnesses: string[]; hosts: {hostId:string;label:string}[] };
  cacheSettings:ViewCacheSettings; onCacheSettings:(s:ViewCacheSettings)=>void; onCacheClear:()=>void; directoryStatus:string; onLoadMore?:()=>void;
  collapsedChildren: ReadonlySet<string>;
  onSearchChange: (query: string) => void;
  onSettingsChange: (patch: Partial<SessionListSettings>) => void;
  onSettingsToggle: () => void;
  onToggleChildren: (key: string) => void;
  onSelect: (key: string, row: SessionListSession) => void;
  scope:string; onScope:(value:string)=>void; onClearFilters:()=>void; onCreate:()=>void; error:string; pending:boolean;
  onAdvancedSearch: (query: string) => void;
  /** How many sessions the local server window holds. */
  loadedCount: number;
  total?: number;

  onLoadMoreSessions?: () => void;
  /** Быстрые фильтры: работают / ждут задачи / среда. */
  quickCounts?: SessionQuickFilterCounts;
  quickStatus?: SessionStatusFilter;
  onQuickStatusChange?: (status: SessionStatusFilter) => void;
  isSessionOnAutopilot?: (harness: string, id: string) => boolean;
}) {
  const [windowSize,setWindowSize]=React.useState(150);
  React.useEffect(()=>setWindowSize(150),[settings.hostId,settings.harness,settings.cwd,settings.project,settings.sort,settings.showAll,searchQuery]);
  // Счётчик и пустой список говорят ровно о том, что на экране.
  const clear=onClearFilters;
  const period=scope==="recent"?"За сутки":scope==="running"?"Сейчас работают":"";
  const labels=[settings.hostId,settings.harness,settings.cwd,settings.project,searchQuery,quickStatus==="waiting"?"Ждут задачи":quickStatus==="working"?"Работают":"",!settings.showAll?"Без завершённых":"",settings.sort!=="activity"?"Сортировка: "+({title:"название",created:"дата создания",harness:"агент",cwd:"папка",status:"статус"}[settings.sort]):""].filter(Boolean);
  return <nav id="herder-chat-list" className="sessions-pane" aria-label="Сессии">
    <div className="sessions-heading"><div><h1>Чаты</h1><small>{total===undefined?"Загрузка…":`показано ${Math.min(entries.length,windowSize)} из ${total}`}</small></div>
      <button className="chat-filter-toggle" aria-expanded={settingsOpen} onClick={onSettingsToggle}>Фильтры <b>{labels.length + Number(Boolean(period))}</b></button></div>
    {(period || labels.length>0) && <div className="chat-filter-summary">{period && <button type="button" className="quiet-button session-period-chip" title={scope==="recent"?"Работающие сессии и активные за сутки — нажмите, чтобы убрать ограничение":"Убрать ограничение по периоду"} onClick={()=>onScope("all")}>{period} ×</button>}{labels.length>0&&<span>{labels.join(" · ")}</span>}<button type="button" className="quiet-button" onClick={clear}>Сбросить</button></div>}
    {searchOpen && <div className="session-search"><input autoFocus value={searchQuery} onChange={(event) => onSearchChange(event.target.value)} placeholder="Название, агент, папка или текст…" aria-label="Поиск по сессиям" /><button type="button" className="rag-advanced-link" onClick={() => onAdvancedSearch(searchQuery)}>Расширенный поиск →</button><small>Поиск по всем сессиям выбранной области.</small></div>}
    {quickCounts && onQuickStatusChange && <SessionQuickFilters counts={quickCounts} status={quickStatus || "all"} allActive={!period && !labels.length}
      onStatusChange={status=>{if(status==="all")clear();else {onScope("all");onQuickStatusChange(status);}}} harness={settings.harness} onHarnessChange={(harness) => onSettingsChange({ harness })} />}
    {settingsOpen && <div className="session-settings" aria-label="Настройки списка сессий">
      <label>Период<select value={scope} onChange={event=>onScope(event.target.value)}><option value="recent">Работают и за последние сутки</option><option value="running">Сейчас работают</option><option value="all">За всё время</option></select></label>
      <label>Поиск<input value={searchQuery} onChange={event=>onSearchChange(event.target.value)} /></label>
      <small>Папка — текущий каталог сессии. Проект — каталог её родительской сессии, если она есть.</small><label>Папка<select value={settings.cwd} onChange={(event) => onSettingsChange({ cwd: event.target.value })}><option value="">Все папки</option>{options.cwds.map((cwd) => <option value={cwd} key={cwd}>{cwd}</option>)}</select></label>
      <label>Проект<select value={settings.project} onChange={(event) => onSettingsChange({ project: event.target.value })}><option value="">Все проекты</option>{options.projects.map((project) => <option value={project} key={project}>{project}</option>)}</select></label>
      <label>Машина<select aria-label="Машина" value={settings.hostId??""} onChange={event=>onSettingsChange({hostId:event.target.value})}><option value="">Все машины</option>{options.hosts.map(host=><option key={host.hostId} value={host.hostId}>{host.label}</option>)}</select></label>
      <label>Агент<select value={settings.harness} onChange={(event) => onSettingsChange({ harness: event.target.value })}><option value="">Все агенты</option>{options.harnesses.map((harness) => <option value={harness} key={harness}>{harness}</option>)}</select></label>
      <label>Сортировка<select value={settings.sort} onChange={(event) => onSettingsChange({ sort: event.target.value as SessionListSort })}><option value="created">По дате создания</option><option value="activity">По активности · раз в 30 с</option><option value="status">По статусу</option><option value="harness">По агенту</option><option value="title">По названию</option><option value="cwd">По папке</option></select></label>
      <label className="session-toggle"><input type="checkbox" aria-label={SESSION_LIST_SHOW_COMPLETED_ARIA} checked={settings.showAll} onChange={(event) => { const next = event.target.checked; onSettingsChange({showAll:next}); }} /> {SESSION_LIST_SHOW_COMPLETED_LABEL}</label><small>{SESSION_LIST_SHOW_COMPLETED_HINT}</small>
    </div>}
    {settingsOpen&&<details className="session-cache-settings"><summary>Быстрое открытие сессий</summary><label>Хранить просмотр в этом браузере<select aria-label="Срок кэша сессий" value={cacheSettings.hours} onChange={e=>onCacheSettings({...cacheSettings,hours:Number(e.target.value)})}><option value={0}>Выключено</option><option value={24}>Сутки</option><option value={72}>3 дня</option><option value={168}>Неделя</option></select></label><label>Размер кэша<select aria-label="Размер кэша сессий" value={cacheSettings.maxMiB} onChange={e=>onCacheSettings({...cacheSettings,maxMiB:Number(e.target.value)})}>{[16,32,64].map(size=><option key={size} value={size}>{size} МБ</option>)}</select></label><small>Только открытые сессии. История остальных остаётся на их машине. При открытии сохранённый просмотр обновляется.</small><button className="quiet-button" onClick={onCacheClear}>Очистить сохранённый просмотр</button></details>}
    {directoryStatus&&<details className="directory-status"><summary>Подключение машин</summary><small role="status">{directoryStatus}</small>{onLoadMore&&<button className="quiet-button" onClick={onLoadMore}>Показать ещё сессии</button>}</details>}
    {pinError && <div className="session-pin-error" role="alert">{pinError}</div>}
    {error && entries.length>0 && <div className="session-pin-error" role="alert">{error}</div>}
    <RescanButton/>
    <div className="session-list" role="list" aria-label="Сессии">
      {entries.slice(0,windowSize).map(({ session, depth, hasChildren }) => {
        const key = keyOf(session);
        const title = cleanSessionTitle(session.title) || session.title || session.id;
        const awaitingPermission = session.needsPermission === true;
        const label = awaitingPermission ? "Ждёт вашего решения" : (dotDisplayLabel(session) ?? statusLabel(session.status));
        const statusClassValue = awaitingPermission ? "waiting" : statusClass(dotDisplayActivity(session) ?? session.status);
        return <div className="session-row-wrap" role="listitem" style={{ "--depth": depth } as React.CSSProperties} key={draftKey(key, session.hostId)}>
          {hasChildren ? <button className="session-fold" aria-label={`Дочерние сессии: ${title}`} onClick={() => onToggleChildren(key)}>{collapsedChildren.has(key) ? "›" : "⌄"}</button> : <span className="session-fold-placeholder" />}
          <div className="session-card">
            <SessionSidebarRow activityRows={activityRows} activityNowMs={Date.now()} session={session} title={title} selected={key === activeKey && session.hostId === activeHost} pinned={pins.includes(sessionPinKey(session) ?? '')}
              canPin={!!pinScope && !!sessionPinKey(session)} canMoveToProject={session.harness === "chatgpt" || session.harness === "zai"} onMoveToProject={() => { /* move-to-project: выбор проекта + ChatGPT API — готовится */ }} statusClass={statusClassValue} statusOverride={awaitingPermission || dotDisplayActivity(session) !== undefined ? label : undefined}
              autopilotOn={isSessionOnAutopilot ? isSessionOnAutopilot(session.harness, session.id) : false}
              onSelect={() => onSelect(key, session)} onPin={() => {const pin = sessionPinKey(session); if (pin) onPin(pin);}} />

          </div>
        </div>;
      })}
      {entries.length>windowSize&&<button className="quiet-button" onClick={()=>setWindowSize(n=>n+150)}>Показать ещё · всего {entries.length}</button>}
      {onLoadMoreSessions&&<button className="quiet-button" onClick={()=>{setWindowSize(n=>n+150);onLoadMoreSessions?.();}}>Догрузить ещё с сервера · всего {total}</button>}
      {!entries.length && <div className="empty-list" role="status">{error || (pending || total!==0 ? "Загрузка…" : "Нет сессий")}</div>}
    </div>
    {!pending && !loading && !error && !entries.length && <div className="empty-chat-mobile-actions"><EmptyChatActions filtered={Boolean(period || labels.length)} onCreate={onCreate} onShowAll={clear}/></div>}
  </nav>;
}

export const SESSION_LIST_WINDOW = 100;
/** Read a fresh offset window atomically; never reuse offsets from the previous list. */
export async function readSessionListWindow(loaded: number, read: (limit:number,cursor?:string)=>Promise<ChatPage>, current:()=>boolean):Promise<ChatPage|undefined> {
  const target=Math.max(SESSION_LIST_WINDOW,loaded), rows=new Map<string,SessionListSession>();
  let first:ChatPage|undefined, cursor:string|undefined;
  while(current()){
    const page=await read(Math.min(500,target-rows.size),cursor);
    if(!current())return undefined;
    first=first?{...first,warming:first.warming||page.warming,partial:first.partial||page.partial}:page;
    const offset=Number(cursor??0), next=page.nextCursor??null, previousSize=rows.size;
    for(const row of page.sessions)rows.set(draftKey(keyOf(row),row.hostId),row);
    if(next!==null && (typeof next!=="string" || !/^[1-9]\d*$/.test(next) || !Number.isSafeInteger(Number(next)) || Number(next)!==offset+page.sessions.length || rows.size===previousSize))throw new Error("Invalid session list cursor");
    if(next===null || rows.size>=target)return {...first,sessions:[...rows.values()],nextCursor:next};
    cursor=next;
  }
}

/** App-owned chat header state and callbacks, no additional state or effects. */
type ChatHeaderData = {
  showCreateSession: boolean; showWorkflows: boolean; showJobs: boolean; showStatistics: boolean; showQuota: boolean;
  activeSession?: SessionListSession; showSessionList: (toggle?: boolean) => void;
  loading: boolean; detailsLoading: boolean; detailsHydrating: boolean;
  setListSettings: React.Dispatch<React.SetStateAction<SessionListSettings>>;
  setMobileView: React.Dispatch<React.SetStateAction<"sessions" | "chat">>;
  setLayoutField: <K extends keyof PanelLayout>(key: K, value: PanelLayout[K]) => void;
  SHOW_DEBUG_TIMINGS: boolean; sessionsTimingMs?: number; activeKey?: string; latestTimingMs?: number; hydrateTimingMs?: number;
  remoteSelection?: MeshAddress; workTargetHosts: WorkTargetHost[]; directory: {localHostId: string}; layout: PanelLayout;
  chatMenuContent: React.ReactNode; loadSessions: () => Promise<unknown>; loadDetails: (key: string) => Promise<unknown>;
  dedicatedSection: boolean; showInspector: boolean;
  setSessionSettingsReturn: React.Dispatch<React.SetStateAction<"autocontinue" | "autopilot" | undefined>>;
  setShowInspector: React.Dispatch<React.SetStateAction<boolean>>;
};

export function ChatHeader({data}: {data: ChatHeaderData}) {
  const {showCreateSession, showWorkflows, showJobs, showStatistics, showQuota, activeSession, showSessionList, loading, detailsLoading, detailsHydrating, setListSettings, setMobileView, setLayoutField, SHOW_DEBUG_TIMINGS, sessionsTimingMs, activeKey, latestTimingMs, hydrateTimingMs, remoteSelection, workTargetHosts, directory, layout, chatMenuContent, loadSessions, loadDetails, dedicatedSection, showInspector, setSessionSettingsReturn, setShowInspector} = data;
  return <header className={`chat-header ${(showCreateSession || showWorkflows || showJobs || showStatistics || showQuota) ? "chat-header-page" : "chat-header-chat"} ${activeSession ? "" : "chat-header-noactive"}`}>
        <button className="mobile-back" onClick={() => showSessionList()} aria-label="К списку сессий">← <span>Сессии</span></button>
        <div className="chat-heading">{showCreateSession ? <><h2>Новый чат</h2><small>Выберите среду, модель и каталог проекта.</small></> : showWorkflows ? <><h2>Рабочие процессы</h2><small>Сценарии на TypeScript, триггеры и запуски.</small></> : showJobs ? <><h2>Задачи</h2><small>Действия по расписанию и фоновые операции.</small></> : showStatistics ? <><span className="eyebrow">AGENT HERDER</span><h2>Статистика</h2><small>Реальные паттерны активности недавних сессий</small></> : showQuota ? <><span className="eyebrow">AGENT HERDER</span><h2>Квота</h2><small>Окна Codex, расход моделей, потребители</small></> : <><span className="eyebrow">{activeSession?.harness || "HERDER"}</span><h2 title={activeSession ? `${activeSession.title || activeSession.id}\n${activeSession.cwd || ""}` : undefined}>{activeSession ? (cleanSessionTitle(activeSession.title) || activeSession.id) : loading ? "Загрузка сессий…" : "Выберите сессию"}{(detailsLoading || detailsHydrating) && <span className="inline-loading-dot chat-loading-dot" role="status" aria-label="Загрузка сессии" />}</h2><small className="chat-session-state">{activeSession?.harness ? <button type="button" className="chat-harness-link" title={`Показать только сессии среды ${activeSession.harness}`} onClick={() => { setListSettings((current) => ({ ...current, harness: activeSession.harness })); setMobileView("sessions"); setLayoutField("chatListOpen", true); }}>{activeSession.harness}</button> : <span />}{activeSession && <><span aria-hidden="true"> · </span><span className={`status-label status-${statusClass(dotDisplayActivity(activeSession) ?? activeSession.status)}`}>{(dotDisplayLabel(activeSession) ?? statusLabel(activeSession.status))}</span></>}</small>{SHOW_DEBUG_TIMINGS && <div className="load-timings" role="status" aria-label="Тайминги загрузки в браузере"><span title="Страница → список сессий готов">sessions <b>{formatLoadTiming(sessionsTimingMs)}</b></span>{activeKey && <><span title="Запрос свежих ходов">latest <b>{detailsLoading ? "…" : formatLoadTiming(latestTimingMs)}</b></span><span title="Фоновая история и метрики">hydrate <b>{detailsHydrating ? "…" : formatLoadTiming(hydrateTimingMs)}</b></span></>}</div>}</>}</div>
        {activeSession && !remoteSelection && !showCreateSession && !showWorkflows && !showJobs && !showStatistics && !showQuota && <SessionWorkTarget
          session={{ id: activeSession.id, harness: activeSession.harness, cwd: activeSession.cwd, hostId: activeSession.hostId }}
          hosts={workTargetHosts}
          localHostId={directory.localHostId}
          expanded={layout.headerOpen}
          onExpandedChange={(value) => setLayoutField("headerOpen", value)}
          settingsMenu={chatMenuContent}
          onApplied={() => { void loadSessions(); if (activeKey) void loadDetails(activeKey); }} />}
        <div className="header-actions">
          {activeKey && !dedicatedSection && <button className={`icon-button session-inspector-button ${showInspector ? "selected-icon" : ""}`} aria-label="Панель сессии" aria-controls={showInspector ? "session-inspector" : undefined} title="Сводка, файлы и настройки сессии" aria-pressed={showInspector} onClick={() => { setSessionSettingsReturn(undefined); setShowInspector((value) => !value); }}><svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.6"><path d="M4 6h16M4 12h16M4 18h16"/><circle cx="9" cy="6" r="2"/><circle cx="15" cy="12" r="2"/><circle cx="9" cy="18" r="2"/></svg></button>}
        </div>
      </header>;
}
