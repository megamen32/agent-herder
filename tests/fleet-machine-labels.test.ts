import {describe,it,expect} from 'vitest';
import {machineName,machineStatus,machineReason,machineChatCounts,sessionWhen,machineChatSummary,sessionMeta} from '../src/web-ui/fleet/machine-labels.js';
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
  expect(machineStatus(host({state:'ready',createHarnesses:[]}))).toBe('Доступна');
  expect(machineReason(host({state:'ready',unavailableInstances:['deepseek-maha-srv']}))).toContain('Не отвечают агенты: deepseek-maha-srv');
});
});

describe('machine cabinet summaries',()=>{
 it('counts chats and confirmed work by machine',()=>{
  expect(machineChatCounts([{hostId:'A',working:true},{hostId:'a',working:false},{hostId:'B',working:true}], 'a')).toEqual({chats:2,working:1});
 });
 it('formats recent chat time without exposing an ISO timestamp',()=>{
  expect(sessionWhen('2026-12-29T08:00:00Z',Date.parse('2026-12-29T08:05:00Z'))).toBe('5 мин. назад');
  expect(sessionWhen('not-a-date',Date.parse('2026-12-29T08:05:00Z'))).toBe('');
 });
});


describe('human-readable machine rows',()=>{
 it('uses correct Russian count words and hides missing counts',()=>{
  expect(machineChatSummary({chats:6,working:1})).toBe('6 чатов · 1 агент работает');
  expect(machineChatSummary({chats:1,working:2})).toBe('1 чат · 2 агента работают');
  expect(machineChatSummary(null)).toBe('');
 });
 it('uses user-facing harness and machine names in recent chat metadata',()=>{
  expect(sessionMeta({harness:'chatgpt',host:host({hostId:'roomhacker-server-100',label:'roomhacker-server-100'}),status:'Выполняет задачу',when:'2 ч. назад'})).toBe('ChatGPT · Сервер 100 · Выполняет задачу · 2 ч. назад');
  expect(sessionMeta({harness:'private-adapter',host:host({hostId:'roomhacker-server-100',label:'roomhacker-server-100'}),status:'',when:''})).toBe('Сервер 100');
 });
});
