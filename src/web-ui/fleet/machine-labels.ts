import type {FleetHost} from '../../mesh/fleet-contract.js';

export const machineName = (host: Pick<FleetHost,'hostId'|'label'>): string => ({
 'roomhacker-server-100':'Сервер 100',
 'server-44':'Сервер 44',
 'roomhacker-server-88':'Сервер 88',
 'MacBook-Pro-User.local':'MacBook Pro · M1',
 'mac-mini-2012.lan':'Mac mini · 2012',
} as Record<string,string>)[host.hostId] ?? host.label;

export const machineStatus = (host: FleetHost): string => ({ready:'Доступна',offline:'Нет связи',unavailable:'Не отвечает',stale:'Нужна проверка'} as const)[host.state];

export const machineReason = (host: FleetHost): string => {
 const missing=host.unavailableInstances?.length?` Не отвечают агенты: ${host.unavailableInstances.join(', ')}.`:'';
 if(host.state==='ready')return `Связь с машиной подтверждена.${missing}`;
 const reasons:Record<string,string>={
  local_herder_not_registered:'Агент на этой машине ещё не подключён к кабинету.', local_control_not_registered:'История доступна, но управление сессиями не подключено.', local_herder_offline:'Служба агента не отвечает. Кабинет проверит её снова автоматически.',
  meshd_send_failed:'Не удалось связаться с агентом этой машины. Кабинет проверит снова автоматически.',
  fleet_read_deadline:'Агент не успел ответить. Кабинет проверит снова автоматически.',
  direct_peer_unavailable:'Не удалось связаться со службой агента. Сама машина может продолжать работать.',
  direct_deadline:'Проверка связи заняла слишком много времени. Попробуйте ещё раз.', direct_ssh_connect_timeout:'SSH-соединение не ответило вовремя. Попробуйте проверить связь снова.', direct_ssh_refused:'Обратное SSH-соединение сейчас недоступно. Нужна повторная проверка.',
  direct_ssh_host_key_unverified:'Не удалось подтвердить доверенное SSH-соединение.',
  direct_native_listener_unavailable:'SSH работает, но служба агента на машине не отвечает.',
  native_owner_identity_mismatch:'Подключение не подтвердило выбранную машину и её пользователя.',
  metadata_expired:'Срок свежих данных истёк. Кабинет обновит их автоматически.', registry_read_failed:'Список подключений сейчас недоступен. Кабинет проверит снова автоматически.',
  host_offline:'Нет свежего подтверждения связи с этой машиной.',
  host_unavailable:'Подключение к этой машине сейчас не подтверждено.',
 };
 return (reasons[host.reason??'']??'Доступность агента пока не подтверждена. Кабинет проверяет связь автоматически.')+missing;
};

export type MachineChatRow = {hostId:string;working:boolean};
export const machineChatCounts = (rows:readonly MachineChatRow[]|null, hostId:string):{chats:number;working:number}|null => rows === null ? null : rows.reduce((count,row)=>row.hostId.toLowerCase()===hostId.toLowerCase()?{chats:count.chats+1,working:count.working+Number(row.working)}:count,{chats:0,working:0});
export const sessionWhen = (value:string, now=Date.now()):string => { const timestamp=Date.parse(value); if(!Number.isFinite(timestamp)) return ''; const minutes=Math.max(0,Math.floor((now-timestamp)/60000)); if(minutes<1) return 'Только что'; if(minutes<60) return `${minutes} мин. назад`; const hours=Math.floor(minutes/60); if(hours<24) return `${hours} ч. назад`; const days=Math.floor(hours/24); return days<7 ? `${days} дн. назад` : new Date(timestamp).toLocaleDateString('ru-RU'); };
