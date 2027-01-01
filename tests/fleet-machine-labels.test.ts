import {describe,it,expect} from 'vitest';
import {machineName,machineStatus,machineReason} from '../src/web-ui/fleet/machine-labels.js';
import {machineChatCounts,sessionWhen,machineCountsLabel,machineTone,chatTitle,fleetVersionLabel} from '../src/web-ui/fleet/FleetCabinet.js';
import type {FleetHost} from '../src/mesh/fleet-contract.js';
const host=(patch:Partial<FleetHost>={}):FleetHost=>({hostId:'MacBook-Pro-User.local',label:'MacBook-Pro-User.local',state:'unavailable',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[],...patch});
// Fast unit expected <1s/max3s: agent outage must not claim the computer is off or expose raw diagnostic payloads.
describe('machine selection explanations',()=>{
 it('names known machines and retains the registered label for unknown machines',()=>{
  expect(machineName(host())).toBe('MacBook Pro · M1');
  expect(machineName(host({hostId:'other',label:'Рабочая станция'}))).toBe('Рабочая станция');
 });
 it('separates unavailable agent from live computer and expired proof',()=>{
  expect(machineReason(host({reason:'direct_peer_unavailable'}))).toContain('Сама машина может продолжать работать');
  expect(machineStatus(host({state:'stale'}))).toBe('Нужна проверка');
  expect(machineReason(host({reason:'metadata_expired'}))).toContain('Срок свежих данных истёк');
  expect(machineReason(host({reason:'metadata_expired'}))).not.toContain('машина выключена');
 });
 it('distinguishes SSH outage, missing listener and confirmed readiness',()=>{
  expect(machineReason(host({reason:'direct_ssh_refused'}))).toContain('Обратное SSH');
  expect(machineReason(host({reason:'direct_native_listener_unavailable'}))).toContain('SSH работает');
  expect(machineReason(host({state:'ready',reason:undefined}))).toContain('подтверждена');
 });
 it('never displays an unrecognized internal reason',()=>{
  expect(machineReason(host({reason:'private_path_or_provider_payload'}))).toContain('проверяет связь автоматически');
  expect(machineReason(host({reason:'meshd_send_failed'}))).toContain('Не удалось связаться');
  expect(machineReason(host({reason:'fleet_read_deadline'}))).toContain('не успел ответить');
  expect(machineStatus(host({state:'ready',createHarnesses:[]}))).toBe('На связи');
  expect(machineReason(host({state:'ready',unavailableInstances:['deepseek-maha-srv']}))).toContain('Не отвечают агенты: deepseek-maha-srv');
});
});

describe('machine cabinet summaries',()=>{
 it('counts chats and confirmed work by machine',()=>{
  expect(machineChatCounts([{hostId:'A',working:true},{hostId:'a',working:false},{hostId:'B',working:true}], 'a')).toEqual({chats:2,working:1});
 });
 it('always has a word and a colour for the state, also for one this page does not know',()=>{
  expect([host({state:'ready'}),host({state:'offline'}),host({state:'stale'}),host({state:'metadata_only' as FleetHost['state']})].map(h=>[machineStatus(h),machineTone(h)]))
   .toEqual([['На связи','ok'],['Нет связи','bad'],['Нужна проверка','wait'],['Нужна проверка','wait']]);
 });
 it('says how many chats a machine has and mentions work only when there is some',()=>{
  expect(machineCountsLabel({chats:6,working:0})).toBe('Недавних чатов: 6');
  expect(machineCountsLabel({chats:6,working:2})).toBe('Недавних чатов: 6, работают 2');
  expect(machineCountsLabel({chats:0,working:0})).toBe('Недавних чатов нет');
  expect(machineCountsLabel(null)).toBe('');
 });
 it('does not show the time stamp an agent gives instead of a name',()=>{
  expect(chatTitle('New session - 2026-12-25T19:57:18.727Z')).toBe('Без названия');
  expect(chatTitle(' ')).toBe('Без названия');
  expect(chatTitle('New session handling')).toBe('New session handling');
 });
 it('shows the build, negotiated protocol and which machine to update',()=>{
  expect(fleetVersionLabel({version:'0.3.0-dev.42+g0123456789ab',protocolVersion:'1.1',compatibility:'compatible'}))
   .toBe('0.3.0-dev.42+g0123456789ab · протокол 1.1 · Совместимо');
  expect(fleetVersionLabel({compatibility:'update_peer'})).toContain('обновите этот узел');
  expect(fleetVersionLabel({compatibility:'update_local'})).toContain('на этой машине');
  expect(fleetVersionLabel({compatibility:'legacy'})).toContain('версия не сообщена');
 });
 it('formats recent chat time without exposing an ISO timestamp',()=>{
  expect(sessionWhen('2026-12-29T08:00:00Z',Date.parse('2026-12-29T08:05:00Z'))).toBe('5 мин. назад');
  expect(sessionWhen('not-a-date',Date.parse('2026-12-29T08:05:00Z'))).toBe('');
 });
});
