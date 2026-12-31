import * as React from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {describe, it, expect} from 'vitest';
import {SessionSidebarRow, listedActivityStatus} from '../src/web-ui/session-sidebar.js';
import type {ActiveActivityRow} from '../src/web-ui/active-activity.js';
import type {SessionListSession} from '../src/web-ui/session-list.js';

describe('sidebar row (focused renderer; expected2s/max20s)', () => {
 it('uses a session link and a separate pin button with one compact identity line', () => {
  const html=renderToStaticMarkup(<SessionSidebarRow session={{id:'native',hostId:'roomhacker-server-100',harness:'codex',title:'Long task title',cwd:'/launch',status:'running',lastActivity:'2026-10-13T12:00:00Z'}} title="Long task title" selected={false} pinned={true} canPin={true} statusClass="running" onSelect={()=>{}} onPin={()=>{}} />);
  expect(html).toMatch(/<a href="\/#\/session\/codex%3Anative\?hostId=roomhacker-server-100"[^>]*>[\s\S]*?<\/a><button type="button" class="session-pin"/);
  expect(html.match(/<button\b/g)).toHaveLength(1);
  expect(html).toContain('Codex · Сервер 100');expect(html).toContain('session-identity');
  expect(html).toContain('aria-pressed="true"');expect(html).toContain('Открепить сессию: Long task title');
  expect(html).not.toContain('/api/');
 });
 it('disables pin before verified host/account metadata is available', () => {
  const html=renderToStaticMarkup(<SessionSidebarRow session={{id:'native',harness:'zcode',title:'Task',cwd:'',status:'idle',lastActivity:''}} title="Task" selected={false} pinned={false} canPin={false} statusClass="idle" onSelect={()=>{}} onPin={()=>{}} />);
  expect(html).toContain('Машина не подтверждена');expect(html).toContain('disabled=""');expect(html).toContain('aria-pressed="false"');
 });
 it('binds the rendered row to exact native identity, owner host and canonical status', () => {
  for(const harness of ['chatgpt','zai','opencode','codex','zcode']){
   const html=renderToStaticMarkup(<SessionSidebarRow session={{id:'native-'+harness,hostId:'roomhacker-server-100',harness,title:'Task',cwd:'',status:'running',lastActivity:''}} title="Task" selected={false} pinned={false} canPin={true} statusClass="running" onSelect={()=>{}} onPin={()=>{}} />);
   expect(html).toContain('data-native-session-id="native-'+harness+'"');
   expect(html).toContain('data-harness="'+harness+'"');
   expect(html).toContain('data-status="running"');
   expect(html).toContain('data-host-id="roomhacker-server-100"');
  }
 });
 it('uses explicit local native identity and never presents a core reference as native', () => {
  const render=(id:string,meta?:Record<string,unknown>,remote?:boolean)=>renderToStaticMarkup(<SessionSidebarRow session={{id,meta,remote,harness:'opencode',title:'Task',cwd:'',status:'stopped',lastActivity:''}} title="Task" selected={false} pinned={false} canPin={false} statusClass="idle" onSelect={()=>{}} onPin={()=>{}} />);
  expect(render('session:core',{nativeSessionId:'ses_native'})).toContain('data-native-session-id="ses_native"');
  expect(render('session:core')).not.toContain('data-native-session-id');
  expect(render('session:core',{nativeSessionId:'session:other-core'})).not.toContain('data-native-session-id');
  expect(render('remote-native',{nativeSessionId:'local-alias'},true)).toContain('data-native-session-id="remote-native"');
  expect(render('ses_native')).not.toContain('data-host-id');
 });
});

describe('sidebar activity evidence (synthetic renderer)', () => {
 const now=Date.parse('2026-01-01T12:00:00Z');
 const original={id:'fixture-session',hostId:'fixture-host',harness:'opencode',title:'Fixture',cwd:'/fixture',status:'stopped',lastActivity:'2026-01-01T11:59:59Z'};
 const active={id:'fixture-session',runtimeHostId:'fixture-host',harness:'opencode',status:'running',activity:{state:'active',observedAt:'2026-01-01T11:59:59Z',expiresAt:'2026-01-01T12:00:10Z'}};
 const render=(activityRows: typeof active[]) => {
  // Structural extra props keep the existing renderer callable before it
  // learns to consume authoritative activity. No App mount or transport.
  const evidence={activityRows,activityNowMs:now};
  return renderToStaticMarkup(<SessionSidebarRow {...evidence} session={original} title="Fixture" selected={false} pinned={false} canPin={false} statusClass="idle" onSelect={()=>{}} onPin={()=>{}}/>);
 };
 it('renders fresh exact activity instead of the obsolete stopped status', () => {
  const html=render([active]);
  expect(html).toContain('data-status="running"');
  expect(html).toContain('<span class="state ok">Работает</span>');
  expect(html).toContain('Выполняет задачу');
  expect(original.status).toBe('stopped');
 });
 it('keeps the old display when activity is absent or not exact and fresh', () => {
  for(const rows of [[],[{...active,runtimeHostId:'other-host'}],[{...active,activity:{...active.activity,expiresAt:'2026-01-01T12:00:00Z'}}]]) {
   const html=render(rows);
   expect(html).toContain('data-status="stopped"');
   expect(html).toContain('Остановлена');
   expect(html).not.toContain('status-dot status-running');
  }
 });
});

describe('listed session display status', () => {
  const now = Date.parse('2026-01-01T12:00:00Z');
  const session: SessionListSession = {
    id: 'fixture-session', harness: 'fixture', hostId: 'fixture-host',
    title: 'Fixture', cwd: '/fixture', status: 'stopped', lastActivity: '2026-01-01T11:59:59Z',
  };
  const active: ActiveActivityRow = {
    id: 'fixture-session', harness: 'fixture', runtimeHostId: 'fixture-host',
    status: 'running', activity: {state: 'active', observedAt: '2026-01-01T11:59:59Z', expiresAt: '2026-01-01T12:00:10Z'},
  };

    it('uses exact fresh evidence without changing the source row', () => {
      expect(listedActivityStatus(session, [active], now)).toBe('running');
      expect(listedActivityStatus({...session, status: 'completed'}, [{...active, status: 'needs_input'}], now)).toBe('needs_input');
      expect(session.status).toBe('stopped');
    });
    it('does not invent activity without fresh exact evidence', () => {
      const cases: ActiveActivityRow[][] = [
        [], [{...active, runtimeHostId: 'other-host'}], [{...active, harness: 'other'}],
        [{...active, id: 'other-session'}], [{...active, runtimeHostId: undefined}],
        [{...active, activity: {...active.activity, state: 'idle'}}],
        [{...active, activity: {...active.activity, expiresAt: '2026-01-01T12:00:00Z'}}],
        [{...active, activity: {...active.activity, expiresAt: undefined}}],
        [{...active, activity: {...active.activity, observedAt: '2026-01-01T12:00:01Z'}}],
        [active, {...active, status: 'needs_input'}],
      ];
      for (const rows of cases) expect(listedActivityStatus(session, rows, now)).toBe('stopped');
      expect(listedActivityStatus({...session, hostId: undefined}, [active], now)).toBe('stopped');
      expect(listedActivityStatus({...session, status: 'idle'}, [], now)).toBe('idle');
      expect(listedActivityStatus({...session, status: 'idle'}, [active], now)).toBe('idle');
    });
});
