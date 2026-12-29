import {describe,it,expect} from 'vitest';
import {machineName,machineStatus,machineReason} from '../src/web-ui/fleet/machine-labels.js';
import {machineChatCounts,sessionWhen} from '../src/web-ui/fleet/FleetCabinet.js';
import type {FleetHost} from '../src/mesh/fleet-contract.js';
const host=(patch:Partial<FleetHost>={}):FleetHost=>({hostId:'MacBook-Pro-User.local',label:'MacBook-Pro-User.local',state:'unavailable',fetchedAt:null,expiresAt:null,generation:null,createHarnesses:[],...patch});
// Fast unit expected <1s/max3s: agent outage must not claim the computer is off or expose raw diagnostic payloads.
describe('machine selection explanations',()=>{
 it('counts known chats and active work per machine without inventing missing counts',()=>{
  const rows=[{hostId:'a',working:true},{hostId:'a',working:false},{hostId:'b',working:true}];
  expect(machineChatCounts(rows,'a')).toEqual({chats:2,working:1});
  expect(machineChatCounts(rows,'c')).toEqual({chats:0,working:0});
  expect(machineChatCounts(null,'a')).toBeNull();
 });
 it('shows short relative chat times and hides invalid timestamps',()=>{
  expect(sessionWhen(new Date(1_000_000-5*60_000).toISOString(),1_000_000)).toBe('5 мин. назад');
  expect(sessionWhen('unknown',1_000_000)).toBe('');
 });
 it('names known machines and retains the registered label for unknown machines',()=>{
  expect(machineName(host())).toBe('MacBook Pro · M1');
  expect(machineName(host({hostId:'other',label:'Рабочая станция'}))).toBe('Рабочая станция');
 });
 it('separates unavailable agent from live computer and expired proof',()=>{
  expect(machineReason(host({reason:'direct_peer_unavailable'}))).toContain('Сама машина может продолжать работать');
   expect(machineStatus(host({state:'stale'}))).toBe('Нужна проверка');
   expect(machineStatus(host({state:'metadata_only' as FleetHost['state']}))).toBe('Только просмотр');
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
