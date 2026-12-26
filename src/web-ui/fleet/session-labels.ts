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

/** Presentation only. Native status continues to control sends and stops. */
export function dotDisplayActivity(session: {harness?:string;meta?:unknown} | undefined): 'running'|'idle'|'unknown'|undefined {
 const value=(session?.meta as {dotDisplayActivity?:unknown}|undefined)?.dotDisplayActivity;
 return session?.harness==='chatgpt' && (value==='running'||value==='idle'||value==='unknown') ? value : undefined;
}
