import type {AgentStatus} from '../../types/common.js';

const labels = {
 running: 'Выполняет задачу',
 idle: 'Ожидает задачи',
 needs_input: 'Ждёт ответа',
 stopped: 'Остановлена',
 error: 'Ошибка сессии',
} satisfies Record<AgentStatus,string>;

export function fleetSessionStatus(status:string):string {
 return Object.hasOwn(labels,status) ? labels[status as AgentStatus] : 'Статус не подтверждён';
}

type DotDisplay = {harness?:string;meta?:unknown};
function dotObservation(session: DotDisplay | undefined) {
 return session?.harness==='chatgpt' ? session.meta as {dotDisplayActivity?:unknown;dotDisplayObservedAtMs?:unknown}|undefined : undefined;
}
/** Presentation only. Native status continues to control sends and stops. */
export function dotDisplayActivity(session: DotDisplay | undefined, now=Date.now()): 'running'|'idle'|'unknown'|undefined {
 const {dotDisplayActivity:value,dotDisplayObservedAtMs:at}=dotObservation(session)??{};
 if(value==='unknown')return 'unknown';
 if(value!=='running'&&value!=='idle')return undefined;
 return typeof at==='number'&&Number.isSafeInteger(at)&&at>0&&now>=at&&now-at<30*60_000 ? value : 'unknown';
}
export function dotDisplayLabel(session: DotDisplay | undefined, now=Date.now()):string|undefined {
 const activity=dotDisplayActivity(session,now);
 if(activity===undefined)return undefined;
 if(activity==='unknown')return 'Статус не подтверждён';
 const at=dotObservation(session)?.dotDisplayObservedAtMs as number;
 const time=new Date(at).toLocaleTimeString('ru-RU',{hour:'2-digit',minute:'2-digit'});
 return `При последней проверке в ${time}: ${activity==='running'?'занят':'свободен'}`;
}
