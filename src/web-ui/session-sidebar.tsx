import { SessionLink } from "./session-link.js";
import * as React from 'react';
import {createPortal} from 'react-dom';
import {readSessionPinState, sessionPinKey, sessionPinStorage, toggleSessionPin, pinStorageKey, sidebarContext, type SidebarSession} from './session-pins.js';
import {relativeTimeRu, resolveSessionDeepLink, sessionTurnLinkFromHash, sessionKey as keyOf} from './session-list.js';
import {activeStatus, isConfirmedActive, type ActiveActivityRow} from './active-activity.js';
import type {SessionListEntry, SessionListSession, SessionListSettings, SessionListSort} from './session-list.js';
import {draftKey} from './composer-queue.js';
import {SessionQuickFilters, chatFilterSummary, chatHeadLine, chatListTitle, chatPeriodLabel, chatRowState, harnessLabel, moreChatsLabel, welcomeChats, type SessionStatusFilter, type SessionQuickFilterCounts} from './session-list-quick-filters.js';
import {SESSION_LIST_SHOW_COMPLETED_ARIA, SESSION_LIST_SHOW_COMPLETED_HINT, SESSION_LIST_SHOW_COMPLETED_LABEL} from './session-list-preferences.js';
import {RescanButton} from './rescan-button.js';
import {sessionDetailsErrorText} from './session-error-text.js';
import type {ViewCacheSettings} from './fleet/view-cache.js';
import {dotDisplayActivity, dotDisplayLabel} from './fleet/RemoteSessionView.js';
import {SessionWorkTarget, type WorkTargetHost} from './session-work-target.js';
import {accountMail, useAccountNames} from './codex-quota-settings.js';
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

export function SessionSidebarRow({session, title, selected, pinned, canPin, statusClass, statusOverride, autopilotOn, activityRows = [], activityNowMs = Number.NaN, onSelect, onPin}: {
  session:SidebarSession; title:string; selected:boolean; pinned:boolean; canPin:boolean; statusClass:string; statusOverride?:string; autopilotOn?:boolean; activityRows?:readonly ActiveActivityRow[]; activityNowMs?:number; onSelect:()=>void; onPin:()=>void;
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
  const accounts = useAccountNames(), mail = accountMail(accounts, session.accountId);
  const subtitle = `${context.harness}${session.account ? ` · ${session.account}` : ''} · ${machine}${when ? ` · ${when}` : ''}`;
  const state = chatRowState({statusClass: displayClass, status: displayedStatus, needsPermission: session.needsPermission === true});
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
    <a href={"/" + sessionAddress(keyOf(session), session.hostId)} className={`session-row ${selected ? 'selected' : ''}`} aria-label={`${title}, ${subtitle}, ${context.status}${autopilotOn ? ', на автопилоте' : ''}`}
      data-native-session-id={nativeSessionId} data-harness={session.harness}
      data-status={displayedStatus} data-host-id={session.hostId || undefined}
      aria-describedby={anchor ? id : undefined} aria-current={selected ? "page" : undefined} onClick={event => { if (!event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) { event.preventDefault(); onSelect(); } }}>
      <span className="session-copy"><span className="session-title-line"><strong>{title}</strong>{autopilotOn && <svg className="session-autopilot-icon" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true"><title>На автопилоте</title><path d="M2 12l9-2 1-7 2 1-1 6 7 3v1l-7-1-2 5-2-1 1-4-7-1z" /></svg>}</span>
        <small className="session-identity">{state && <span className={`state ${state.tone}`}>{state.word}</span>}{state && <span aria-hidden="true"> · </span>}{subtitle}</small></span>
    </a>
    <button type="button" className="session-pin" aria-pressed={pinned} aria-label={`${pinned ? 'Открепить' : 'Закрепить'} сессию: ${title}`}
      disabled={!canPin} title={!canPin ? 'Данные машины и кабинета ещё загружаются' : pinned ? 'Открепить сессию' : 'Закрепить сессию'} onClick={onPin}>
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true"><path d="M8 3h8M9 3v5l-3 3v3h12v-3l-3-3V3M12 14v7" /></svg>
    </button>
    <SessionLink link={session.link}/>
    {anchor && createPortal(<div ref={tooltip} id={id} role="tooltip" className="session-context-tooltip" style={position}>
      <strong>{title}</strong><dl>
        <dt>Среда</dt><dd>{context.harness}</dd>{session.account && <><dt>Аккаунт</dt><dd>{session.account}{mail ? <><br/>{mail}</> : null}</dd></>}<dt>Машина</dt><dd>{machine}</dd>
        {context.currentCwd ? <><dt>Папка</dt><dd>{context.currentCwd}</dd></> : <><dt>Папка</dt><dd>Не подтверждена</dd></>}
        {context.launchCwd && context.launchCwd !== context.currentCwd && <><dt>Папка запуска</dt><dd>{context.launchCwd}</dd></>}
        <dt>Модель</dt><dd>{context.model}</dd><dt>Состояние</dt><dd>{context.status}</dd><dt>Обновлено</dt><dd>{context.updated}</dd>
        {context.goal ? <><dt>Цель</dt><dd>{context.goal}</dd></> : null}
        {context.result ? <><dt>Результат</dt><dd>{context.result}</dd></> : null}
      </dl>
    </div>, document.body)}
  </div>;
}

export function EmptyChatActions({ onCreate, onShowAll, filtered }: { onCreate: () => void; onShowAll: () => void; filtered: boolean }) {
  return <div className="empty-chat-actions"><button type="button" className="btn" onClick={onCreate}>Новый чат</button>{filtered && <button type="button" className="btn" onClick={onShowAll}>Показать все чаты</button>}</div>;
}

/** A chat that did not open: one plain message, with backend codes kept out of the busy state. */
export function ChatOpenProblem({error, onRetry}: {error: string; onRetry?: () => void}) {
  const text = sessionDetailsErrorText(error);
  const busy = /^node_busy\b/.test(error);
  return <div className="chat-open-problem notice wait" role="alert"><strong>{text?.reason}</strong><span>{text?.hint}</span>
    {onRetry && <button type="button" className="btn" onClick={onRetry}>Повторить</button>}
    {!busy && <details><summary>Подробности</summary><code>{error}</code></details>}</div>;
}

/** After some seconds the wait gets a reason, so that the page does not look frozen. */
function ListOnItsWay() {
  const [slow, setSlow] = React.useState(false);
  React.useEffect(() => { const timer = window.setTimeout(() => setSlow(true), 6000); return () => window.clearTimeout(timer); }, []);
  return <>Загружаю чаты…<br/><span className="hint">{slow ? "Агенты отвечают медленно: так бывает пару минут после перезапуска пастуха. Список появится сам." : "Новый чат можно начать уже сейчас."}</span></>;
}

/** The start page: nobody chose a chat yet, so none is opened. */
export function ChatWelcome({entries, total, filtered, onCreate, onShowAll, onOpen}: {
  entries: readonly SessionListEntry[]; total?: number; filtered: boolean;
  onCreate: () => void; onShowAll: () => void; onOpen: (key: string, row: SessionListSession) => void;
}) {
  if (total === 0) return <div className="empty"><strong>{filtered ? "Не нашли чаты по этим фильтрам" : "Пока нет чатов"}</strong><EmptyChatActions filtered={filtered} onCreate={onCreate} onShowAll={onShowAll}/></div>;
  const live = welcomeChats(entries);
  return <div className="chat-welcome">
    <p className="chat-welcome-lead">Пастух запускает агентов на ваших машинах и доводит их работу до конца.</p>
    <button type="button" className="btn main" onClick={onCreate}>Новый чат</button>
    {live.length > 0 && <section className="chat-welcome-live" aria-label="Работают или ждут сейчас"><h2 className="section-title">Работают или ждут сейчас</h2>
      <ul className="rows">{live.map(({session}) => {
        const name = chatListTitle({...session, title: cleanSessionTitle(session.title) || session.title});
        const state = chatRowState({statusClass: statusClass(session.status), status: session.status, needsPermission: session.needsPermission === true});
        return <li key={draftKey(keyOf(session), session.hostId)}><a className="chat-welcome-open" href={"/" + sessionAddress(keyOf(session), session.hostId)} onClick={event => { if (!event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) { event.preventDefault(); onOpen(keyOf(session), session); } }}>
          <span className="row-top"><strong>{name}</strong>{state && <span className={`state ${state.tone}`}>{state.word}</span>}</span>
          <span className="row-sub">{[harnessLabel(session.harness), session.account, machineName(session.hostId, session.hostLabel), relativeTimeRu(session.lastActivity)].filter(Boolean).join(" · ")}</span>
        </a><SessionLink link={session.link}/></li>;
      })}</ul></section>}
  </div>;
}

export function SessionList({ scope,onScope,onClearFilters,onCreate,error,pending,entries, activityRows, pins, pinScope, onPin, pinError, activeKey, activeHost, loading, settings, settingsOpen, searchQuery, options, collapsedChildren, onSearchChange, onSettingsChange, onSettingsToggle, onToggleChildren, onSelect, onAdvancedSearch, cacheSettings, onCacheSettings, onCacheClear, directoryStatus, onLoadMore, total, onLoadMoreSessions, quickCounts, quickStatus, onQuickStatusChange, isSessionOnAutopilot, }: {
  entries: SessionListEntry[]; activityRows: readonly ActiveActivityRow[];
  pins:readonly string[]; pinScope:string; onPin:(key:string)=>void; pinError:string;
  activeKey?: string;
  activeHost?: string;
  loading: boolean;
  refreshing: boolean;
  settings: SessionListSettings;
  settingsOpen: boolean;
  /** The search field is always shown; kept for callers. */
  searchOpen?: boolean;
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
  /** Быстрые фильтры: работают / ждут / все. */
  quickCounts?: SessionQuickFilterCounts;
  quickStatus?: SessionStatusFilter;
  onQuickStatusChange?: (status: SessionStatusFilter) => void;
  isSessionOnAutopilot?: (harness: string, id: string) => boolean;
}) {
  const [windowSize,setWindowSize]=React.useState(150);
  React.useEffect(()=>setWindowSize(150),[settings.hostId,settings.harness,settings.cwd,settings.project,settings.sort,settings.showAll,searchQuery]);
  // Счётчик и пустой список говорят ровно о том, что на экране.
  const clear=onClearFilters;
  const period=chatPeriodLabel(scope);
  const labels=chatFilterSummary({settings,searchQuery,quickStatus,hosts:options.hosts});
  const shown=Math.min(entries.length,windowSize);
  const more=moreChatsLabel(shown,onLoadMoreSessions?Math.max(total??0,entries.length):entries.length);
  const showMore=()=>{setWindowSize(n=>n+150);if(entries.length<=windowSize)onLoadMoreSessions?.();};
  return <nav id="herder-chat-list" className="sessions-pane" aria-label="Чаты">
    <div className="sessions-heading"><h1>Чаты{total!==undefined&&<span className="chat-count" aria-label={`, всего ${total}`}>{total}</span>}</h1>
      <button type="button" className="btn chat-filter-toggle" aria-expanded={settingsOpen} onClick={onSettingsToggle}>Фильтры{labels.length>0&&<b>{labels.length}</b>}</button></div>
    <div className="session-search"><input type="search" value={searchQuery} onChange={(event) => onSearchChange(event.target.value)} placeholder="Найти чат" aria-label="Найти чат" title="Ищет по названию, среде, папке и тексту чатов" /></div>
    {quickCounts && onQuickStatusChange && <SessionQuickFilters counts={quickCounts} period={period} status={quickStatus || "all"} onStatusChange={onQuickStatusChange} />}
    {labels.length>0 && <div className="chat-filter-summary"><span>{labels.join(" · ")}</span><button type="button" className="chat-filter-reset" onClick={clear}>Сбросить</button></div>}
    {settingsOpen && <div className="session-settings" aria-label="Фильтры чатов">
      <label>Период<select value={scope} onChange={event=>onScope(event.target.value)}><option value="recent">Работают и за последние сутки</option><option value="running">Сейчас работают</option><option value="all">За всё время</option></select></label>
      {settings.startedBy!==undefined && <label>Кто начал<select value={settings.startedBy} onChange={event=>onSettingsChange({startedBy:event.target.value})}><option value="mine">Мои чаты</option><option value="agents">Чаты, которые запустили агенты</option><option value="">Все чаты</option></select></label>}
      <label>Машина<select aria-label="Машина" value={settings.hostId??""} onChange={event=>onSettingsChange({hostId:event.target.value})}><option value="">Все машины</option>{options.hosts.map(host=><option key={host.hostId} value={host.hostId}>{host.label}</option>)}</select></label>
      <label>Среда<select aria-label="Среда" value={settings.harness} onChange={(event) => onSettingsChange({ harness: event.target.value })}><option value="">Все среды</option>{options.harnesses.map((harness) => <option value={harness} key={harness}>{harnessLabel(harness)}</option>)}</select></label>
      <label>Папка<select value={settings.cwd} onChange={(event) => onSettingsChange({ cwd: event.target.value })}><option value="">Все папки</option>{options.cwds.map((cwd) => <option value={cwd} key={cwd}>{cwd}</option>)}</select></label>
      <label>Проект<select value={settings.project} onChange={(event) => onSettingsChange({ project: event.target.value })}><option value="">Все проекты</option>{options.projects.map((project) => <option value={project} key={project}>{project}</option>)}</select></label>
      <label>Порядок<select value={settings.sort} onChange={(event) => onSettingsChange({ sort: event.target.value as SessionListSort })}><option value="activity">Сначала свежие</option><option value="created">По дате создания</option><option value="status">По состоянию</option><option value="harness">По среде</option><option value="title">По названию</option><option value="cwd">По папке</option></select></label>
      <label className="session-toggle"><input type="checkbox" aria-label={SESSION_LIST_SHOW_COMPLETED_ARIA} checked={settings.showAll} onChange={(event) => { const next = event.target.checked; onSettingsChange({showAll:next}); }} /> {SESSION_LIST_SHOW_COMPLETED_LABEL}</label><small>{SESSION_LIST_SHOW_COMPLETED_HINT}</small>
      <div className="session-settings-actions"><button type="button" className="btn" onClick={() => onAdvancedSearch(searchQuery)}>Искать в тексте всех чатов</button><RescanButton/></div>
      {directoryStatus&&<p className="hint" role="status">{directoryStatus}{onLoadMore&&<> <button type="button" className="chat-filter-reset" onClick={onLoadMore}>Загрузить чаты остальных машин</button></>}</p>}
      <details className="session-cache-settings"><summary>Подробности</summary><label>Хранить открытые чаты в этом браузере<select aria-label="Срок кэша сессий" value={cacheSettings.hours} onChange={e=>onCacheSettings({...cacheSettings,hours:Number(e.target.value)})}><option value={0}>Выключено</option><option value={24}>Сутки</option><option value={72}>3 дня</option><option value={168}>Неделя</option></select></label><label>Сколько места занять<select aria-label="Размер кэша сессий" value={cacheSettings.maxMiB} onChange={e=>onCacheSettings({...cacheSettings,maxMiB:Number(e.target.value)})}>{[16,32,64].map(size=><option key={size} value={size}>{size} МБ</option>)}</select></label><small>Так открытый раньше чат показывается сразу, а свежие сообщения подтягиваются следом.</small><button type="button" className="btn" onClick={onCacheClear}>Очистить сохранённое</button></details>
    </div>}
    {pinError && <div className="notice bad session-pin-error" role="alert">{pinError}</div>}
    {error && entries.length>0 && <div className="notice bad session-pin-error" role="alert">{error}</div>}
    <div className="session-list" role="list" aria-label="Чаты">
      {entries.slice(0,windowSize).map(({ session, depth, hasChildren }) => {
        const key = keyOf(session);
        const title = chatListTitle({...session, title: cleanSessionTitle(session.title) || session.title});
        const awaitingPermission = session.needsPermission === true;
        const label = awaitingPermission ? "Ждёт вашего решения" : (dotDisplayLabel(session) ?? statusLabel(session.status));
        const statusClassValue = awaitingPermission ? "waiting" : statusClass(dotDisplayActivity(session) ?? session.status);
        return <div className="session-row-wrap" role="listitem" style={{ "--depth": depth } as React.CSSProperties} key={draftKey(key, session.hostId)}>
          {hasChildren ? <button className="session-fold" aria-label={`Вложенные чаты: ${title}`} onClick={() => onToggleChildren(key)}>{collapsedChildren.has(key) ? "›" : "⌄"}</button> : <span className="session-fold-placeholder" />}
          <div className="session-card">
            <SessionSidebarRow activityRows={activityRows} activityNowMs={Date.now()} session={session} title={title} selected={key === activeKey && session.hostId === activeHost} pinned={pins.includes(sessionPinKey(session) ?? '')}
              canPin={!!pinScope && !!sessionPinKey(session)} statusClass={statusClassValue} statusOverride={awaitingPermission || dotDisplayActivity(session) !== undefined ? label : undefined}
              autopilotOn={isSessionOnAutopilot ? isSessionOnAutopilot(session.harness, session.id) : false}
              onSelect={() => onSelect(key, session)} onPin={() => {const pin = sessionPinKey(session); if (pin) onPin(pin);}} />
          </div>
        </div>;
      })}
      {more&&<button type="button" className="btn chat-list-more" onClick={showMore}>{more}</button>}
      {!entries.length && <div className="empty-list" role="status">{error || (pending || total!==0 ? <ListOnItsWay/> : settings.startedBy==="mine" ? "Ваших чатов здесь нет" : "Чатов пока нет")}</div>}
      {!pending && settings.startedBy==="mine" && <p className="hint chat-list-hidden">Чаты, которые запустили сами агенты, скрыты. <button type="button" className="chat-filter-reset" onClick={()=>onSettingsChange({startedBy:""})}>Показать</button></p>}
    </div>
    {!pending && !loading && !error && !entries.length && <div className="empty-chat-mobile-actions"><EmptyChatActions filtered={labels.length>0 || scope!=="all"} onCreate={onCreate} onShowAll={clear}/></div>}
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
  showCreateSession: boolean;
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

/** Title and one muted line: state, agent, machine. The folder lives in the side panel. */
function ActiveChatHeading({session, loading, onAgent}: {session: SessionListSession; loading: boolean; onAgent: () => void}) {
  const name = chatListTitle({...session, title: cleanSessionTitle(session.title) || session.title});
  const word = dotDisplayLabel(session) ?? statusLabel(session.status);
  const tone = chatRowState({statusClass: statusClass(dotDisplayActivity(session) ?? session.status), status: session.status, needsPermission: session.needsPermission === true})?.tone;
  const machine = machineName(session.hostId, session.hostLabel), mail = accountMail(useAccountNames(), session.accountId);
  return <><h2 title={`${name}\n${chatHeadLine({state: word, agent: session.harness, machine})}`}>{name}{loading && <span className="inline-loading-dot chat-loading-dot" role="status" aria-label="Загружаю чат" />}</h2>
    <SessionLink link={session.link}/><small className="chat-session-state"><span className={tone ? `state ${tone}` : "chat-state-word"}>{word}</span><span aria-hidden="true"> · </span><button type="button" className="chat-harness-link" title={`Показать только чаты среды ${harnessLabel(session.harness)}`} onClick={onAgent}>{harnessLabel(session.harness)}</button>{session.account && <><span aria-hidden="true"> · </span><span title={mail}>{session.account}</span></>}<span aria-hidden="true"> · </span><span>{machine}</span></small></>;
}

export function ChatHeader({data}: {data: ChatHeaderData}) {
  const {showCreateSession, activeSession, showSessionList, loading, detailsLoading, detailsHydrating, setListSettings, setMobileView, setLayoutField, SHOW_DEBUG_TIMINGS, sessionsTimingMs, activeKey, latestTimingMs, hydrateTimingMs, remoteSelection, workTargetHosts, directory, layout, chatMenuContent, loadSessions, loadDetails, dedicatedSection, showInspector, setSessionSettingsReturn, setShowInspector} = data;
  return <header className={`chat-header ${showCreateSession ? "chat-header-page" : "chat-header-chat"} ${activeSession ? "" : "chat-header-noactive"}`}>
        <button className="mobile-back" onClick={() => showSessionList()} aria-label="К списку чатов">← <span>Чаты</span></button>
        <div className="chat-heading">{showCreateSession ? <h2>Новый чат</h2> : activeSession ? <ActiveChatHeading session={activeSession} loading={detailsLoading || detailsHydrating} onAgent={() => { setListSettings((current) => ({ ...current, harness: activeSession.harness })); setMobileView("sessions"); setLayoutField("chatListOpen", true); }} /> : null}{SHOW_DEBUG_TIMINGS && !showCreateSession && <div className="load-timings" role="status" aria-label="Тайминги загрузки в браузере"><span title="Страница → список сессий готов">sessions <b>{formatLoadTiming(sessionsTimingMs)}</b></span>{activeKey && <><span title="Запрос свежих ходов">latest <b>{detailsLoading ? "…" : formatLoadTiming(latestTimingMs)}</b></span><span title="Фоновая история и метрики">hydrate <b>{detailsHydrating ? "…" : formatLoadTiming(hydrateTimingMs)}</b></span></>}</div>}</div>
        {activeSession && !remoteSelection && !showCreateSession && <SessionWorkTarget
          session={{ id: activeSession.id, harness: activeSession.harness, cwd: activeSession.cwd, hostId: activeSession.hostId }}
          hosts={workTargetHosts}
          localHostId={directory.localHostId}
          expanded={layout.headerOpen}
          onExpandedChange={(value) => setLayoutField("headerOpen", value)}
          settingsMenu={chatMenuContent}
          onApplied={() => { void loadSessions(); if (activeKey) void loadDetails(activeKey); }} />}
        <div className="header-actions">
          {activeKey && !dedicatedSection && <button className={`icon-button session-inspector-button ${showInspector ? "selected-icon" : ""}`} aria-label="Панель чата" aria-controls={showInspector ? "session-inspector" : undefined} title="Папка, сводка и настройки чата" aria-pressed={showInspector} onClick={() => { setSessionSettingsReturn(undefined); setShowInspector((value) => !value); }}><svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.6"><path d="M4 6h16M4 12h16M4 18h16"/><circle cx="9" cy="6" r="2"/><circle cx="15" cy="12" r="2"/><circle cx="9" cy="18" r="2"/></svg></button>}
        </div>
      </header>;
}

/** Persist only the fields used for display and locating this chat, never the
 * raw metadata, permissions, transport receipts or attachment configuration. */
export function cacheableChatRow(row:SessionListSession):SessionListSession {
 const {id,harness,hostId,hostLabel,remote,title,cwd,project,status,lastActivity,createdAt,lastMessage,account,accountId}=row;
 const {parentSessionKey,nativeSessionId}=row.meta??{};
 return {id,harness,hostId,hostLabel,remote,title,cwd,status,lastActivity,createdAt,lastMessage,account,accountId,
  project:project&&{launchCwd:project.launchCwd,currentCwd:project.currentCwd,source:project.source},
  meta:{parentSessionKey,nativeSessionId:typeof nativeSessionId==='string'?nativeSessionId:undefined}};
}

export function cacheableChatPage(page:import('../web/chat-query.js').ChatPage):import('../web/chat-query.js').ChatPage {
 const {total,options,applied,counts}=page;
 const {hosts,cwds,projects,harnesses,startedBy}=options as typeof options & {startedBy?:string[]};
 return {sessions:page.sessions.map(cacheableChatRow),total,nextCursor:null,warming:false,
  options:{hosts,cwds,projects,harnesses,...(startedBy?{startedBy}:{})},applied,counts};
}

export function cacheableMessages(messages:readonly import('../types/index.js').SessionMessageView[]){
 return messages.map(({id,role,model,timestamp,text,turnId,phase,nativeMessageId,nativeInputType,inputId,endTurn,completionStatus,nativeParentMessageId,parts})=>({
  id,role,model,timestamp,text,turnId,phase,nativeMessageId,nativeInputType,inputId,endTurn,completionStatus,nativeParentMessageId,
  parts:parts.map(({type,text,name,input,output,error,fileName,imageUrl})=>({
   type,text,name,input,output,error,fileName,
   // A remote/signed attachment URL can contain a bearer grant.
   imageUrl:type==='image'&&imageUrl?.startsWith('data:image/')?imageUrl:undefined,
  })),
 }));
}
