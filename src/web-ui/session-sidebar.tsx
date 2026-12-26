import * as React from 'react';
import {createPortal} from 'react-dom';
import {readSessionPinState, sessionPinStorage, toggleSessionPin, pinStorageKey, sidebarContext, type SidebarSession} from './session-pins.js';
import {relativeTimeRu, resolveSessionDeepLink, sessionTurnLinkFromHash} from './session-list.js';
import {activeStatus, isConfirmedActive, type ActiveActivityRow} from './active-activity.js';
import type {SessionListSession} from './session-list.js';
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
