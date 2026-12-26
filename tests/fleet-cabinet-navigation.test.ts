import {describe,it,expect,vi} from 'vitest';
import {createElement} from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {fleetSessionStatus,dotDisplayActivity} from '../src/web-ui/fleet/session-labels.js';
import {FleetCabinet} from '../src/web-ui/fleet/FleetCabinet.js';

describe('Fleet cabinet navigation (fast unit; expected 1s/max 10s; no native sessions)',()=>{
 it('puts connection state before host actions and does not render a half-active form',()=>{
  const client={hosts:vi.fn(),sessions:vi.fn(),create:vi.fn()} as any;
  const html=renderToStaticMarkup(createElement(FleetCabinet,{client,defaultHostId:'roomhacker-server-100'}));
  const header=html.slice(html.indexOf('<header>'),html.indexOf('</header>'));
  expect(header).toContain('Проверяю…');
  expect(header).not.toContain('К сессиям');
  expect(header).not.toContain('Переходы по кабинету');
  for(const host of ['roomhacker-server-100','server-44','roomhacker-server-88','mac-mini-2012.lan','MacBook-Pro-User.local'])expect(html).toContain(`value="${host}"`);
  expect(html).toContain('Получаю список машин');
  expect(html).not.toContain('aria-label="Список сессий"');
  expect(html).not.toContain('aria-label="Новая сессия"');
  expect(html).not.toContain('Режим Codex');
  expect(client.create).not.toHaveBeenCalled();
 });
 it('translates every native session state and keeps unknown diagnostics out of the label',()=>{
  for(const [state,label] of Object.entries({running:'Выполняет задачу',idle:'Ожидает задачи',needs_input:'Ждёт ответа',stopped:'Остановлена',error:'Ошибка сессии'})){
   expect(fleetSessionStatus(state)).toBe(label);
  }
  for(const unknown of ['private_diagnostic_payload','__proto__',''])expect(fleetSessionStatus(unknown)).toBe('Статус не подтверждён');
 });
 it('uses only explicit Dot display metadata without changing native activity',()=>{
  const native={harness:'chatgpt',status:'idle',meta:{dotDisplayActivity:'running'}};
  expect(dotDisplayActivity(native)).toBe('running');
  expect(native.status).toBe('idle');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'unknown'}})).toBe('unknown');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'idle'}})).toBe('idle');
  expect(dotDisplayActivity({...native,meta:{dotDisplayActivity:'private'}})).toBeUndefined();
  expect(dotDisplayActivity({...native,harness:'codex'})).toBeUndefined();
 });
 it('keeps direct creation focused on connection until capabilities are confirmed',()=>{
  const html=renderToStaticMarkup(createElement(FleetCabinet,{creationMode:true,defaultHostId:'roomhacker-server-100'}));
  expect(html).toContain('fleet-cabinet-creating');
  expect(html).not.toContain('Переходы по кабинету');
  expect(html).toContain('Сервер 100 · Нужна проверка');
  expect(html).not.toContain('aria-label="Новая сессия"');
  expect(html).not.toContain('Создать на выбранной машине');
 });
});
