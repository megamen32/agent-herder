import {describe,it,expect,vi} from 'vitest';
import {createElement} from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {fleetSessionStatus} from '../src/web-ui/fleet/session-labels.js';
import {dotDisplayActivity,dotDisplayLabel} from '../src/web-ui/fleet/RemoteSessionView.js';
import {FleetCabinet,silentAgents} from '../src/web-ui/fleet/FleetCabinet.js';

describe('Fleet cabinet navigation (fast unit; expected 1s/max 10s; no native sessions)',()=>{
 it('names the machines at once and claims nothing about them before the answer',()=>{
  const client={hosts:vi.fn(),sessions:vi.fn(),create:vi.fn()} as any;
  const html=renderToStaticMarkup(createElement(FleetCabinet,{client,defaultHostId:'roomhacker-server-100'}));
  expect(html.slice(html.indexOf('<header>'),html.indexOf('</header>'))).toContain('Обновляю…');
  for(const label of ['Сервер 100','Сервер 44','Сервер 88','Mac mini · 2012','MacBook Pro · M1'])expect(html).toContain(label);
  expect(html).toContain('aria-pressed="true"');
  expect(html).toContain('Проверяю…');
  expect(html).not.toContain('На связи');
  expect(html).not.toContain('Последние чаты');
  expect(client.create).not.toHaveBeenCalled();
 });
 it('translates every native session state and keeps unknown diagnostics out of the label',()=>{
  for(const [state,label] of Object.entries({running:'Выполняет задачу',idle:'Ожидает задачи',needs_input:'Ждёт ответа',stopped:'Остановлена',error:'Ошибка сессии'})){
   expect(fleetSessionStatus(state)).toBe(label);
  }
  for(const unknown of ['private_diagnostic_payload','__proto__',''])expect(fleetSessionStatus(unknown)).toBe('Статус не подтверждён');
 });
 it('uses only explicit Dot display metadata without changing native activity',()=>{
  const now=1_800_000_000_000, at=now-60_000;
  const native={harness:'chatgpt',status:'idle',meta:{dotDisplayActivity:'running',dotDisplayObservedAtMs:at}};
  expect(dotDisplayActivity(native,now)).toBe('running');
  expect(dotDisplayLabel(native,now)).toMatch(/^При последней проверке в [0-9:]+: занят$/);
  expect(native.status).toBe('idle');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'unknown'}},now)).toBe('unknown');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'idle',dotDisplayObservedAtMs:at}},now)).toBe('idle');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'idle'}},now)).toBe('unknown');
  expect(dotDisplayActivity(native,at+30*60_000)).toBe('unknown');
  expect(dotDisplayActivity(native,at-1)).toBe('unknown');
  expect(dotDisplayLabel(native,at+30*60_000)).toBe('Статус не подтверждён');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'private'}},now)).toBeUndefined();
  expect(dotDisplayActivity({...native,harness:'fixture-adapter'},now)).toBe('running');
 });
 it('names the agents that did not hand over their chats',()=>{
  const host=(hostId:string,unavailableInstances?:string[])=>({hostId,label:hostId,state:'ready',unavailableInstances}) as any;
  expect(silentAgents([host('server-44'),host('other',[])])).toBe('');
  expect(silentAgents([host('roomhacker-server-100',['a','b']),host('server-44',['c'])])).toBe('Сервер 100: a, b; Сервер 44: c');
 });
});
