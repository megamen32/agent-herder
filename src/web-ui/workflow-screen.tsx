import * as React from "react";
import {
  createWorkflowClient,
  type WorkflowAutomation,
  type WorkflowClient,
  type WorkflowDefinition,
  type WorkflowDefinitionSummary,
  type WorkflowExecution,
  type WorkflowListBlock,
  type WorkflowListStatus,
  type WorkflowOverview,
  type WorkflowRunStatus,
  type WorkflowStartReceipt,
  type WorkflowStep,
} from "./workflow-api.js";
import { declaredSteps } from "./workflow-inspection.js";
import { automationUpdate, scheduleFailure, type WorkflowAutomationAction } from "./workflow-policy.js";
import { promptItem, workSubject } from "./scheduled-tasks.js";
import { plural } from "./projects-settings.js";
import "./workflow-screen.css";

type WorkflowSection = "definitions" | "automations" | "executions" | "active";
type PendingStart = WorkflowStartReceipt & {reason?: string};

const EMPTY_OVERVIEW: WorkflowOverview = { definitions: [], automations: [], executions: [], activeRuns: [] };
const LOADING_OVERVIEW: WorkflowOverview = { ...EMPTY_OVERVIEW, listStatus: { definitions: "loading", automations: "loading", runs: "loading" } };
export const workflowBlockMessage = (status: WorkflowListStatus | undefined, block: WorkflowListBlock, hasData: boolean): string => {
  if (hasData) return "";
  const state = status?.[block] ?? "ready";
  return state === "loading" ? "Список ещё загружается" : state === "failed" ? "Не удалось загрузить, повторим сами" : "";
};
export const mergeWorkflowOverview = (previous: WorkflowOverview, next: WorkflowOverview): WorkflowOverview => {
  if (!next.listStatus) return next;
  const keep = (block: WorkflowListBlock) => next.listStatus?.[block] !== "ready";
  const keepDefinitions = keep("definitions") && previous.definitions.length > 0;
  const keepAutomations = keep("automations") && previous.automations.length > 0;
  const keepRuns = keep("runs") && previous.executions.length + previous.activeRuns.length > 0;
  return { ...next,
    archived: keepDefinitions ? previous.archived : next.archived,
    definitions: keepDefinitions ? previous.definitions : next.definitions,
    automations: keepAutomations ? previous.automations : next.automations,
    executions: keepRuns ? previous.executions : next.executions,
    activeRuns: keepRuns ? previous.activeRuns : next.activeRuns };
};
const NEW_WORKFLOW_SOURCE = `export default async function main() {
  await phase("Start");
  await log("Workflow started");
}
`;

const titles: Record<string,string> = {
  'hand-out':'Раздача задач агентам', 'merge-green':'Слияние проверенных изменений',
  'limit-handover':'Передача работы при исчерпании лимита', 'roadmap-check':'Проверка плана работ',
  'dots-hourly':'Ежечасная проверка Dots', 'dots-lead':'Координация Dots',
  'autopilot-discovery':'Поиск задач для автопилота', 'ci-repair':'Исправление ошибок сборки',
  'daily-check':'Ежедневная проверка', 'nightly-live-path':'Ночная проверка сервиса',
  'worktree-sweep':'Уборка брошенных рабочих копий', 'unfinished-review':'Разбор брошенных сессий',
};
export const processTitle = (name:string) => Object.hasOwn(titles,name) ? titles[name] :
  /^acceptance-/.test(name) ? 'Проверка запуска' : name.replace(/[-_.][a-f\d]{8,}$/i,'').replace(/[-_.]+/g,' ') || 'Без названия';
export const descriptionOf = (source='') => source.match(/^\s*(?:\/\/|\/\*+|\*)\s*([^\n*]+?[.!?](?=\s|$)|[^\n*]+)/m)?.[1].trim();
export const scenarioRows = <T extends {name:string; usedAt?:number; description?:string},>(items:T[], query:string) =>
  items.filter(x=>`${x.name} ${processTitle(x.name)} ${x.description ?? ''}`.toLowerCase().includes(query.trim().toLowerCase())).sort((a,b)=>(b.usedAt ?? 0)-(a.usedAt ?? 0));
export const lifetime = (ms?:number) => ms && ms > 946684800000 ? `Временный, уйдёт в архив ${new Date(ms).toLocaleDateString('ru',{day:'numeric',month:'long'})}` : 'Временный';
export const scheduleText = (cron:string) => {
  const minutes = cron.match(/^\*\/(\d+) \* \* \* \*$/);
  const daily = cron.match(/^(\d+) (\d+) \* \* \*$/);
  if (daily) return `Ежедневно в ${daily[2].padStart(2,'0')}:${daily[1].padStart(2,'0')} UTC`;
  const hourly = cron.match(/^(\d+) \* \* \* \*$/);
  if (hourly && hourly[1]!=='0') return `Каждый час в ${hourly[1]} мин`;
  if (minutes) return `Каждые ${minutes[1]} мин`;
  return cron === '* * * * *' ? 'Каждую минуту' : cron === '0 * * * *' ? 'Каждый час' : 'По расписанию';
};
const triggerText = ({trigger}:WorkflowAutomation) => trigger.kind==='cron' ? scheduleText(trigger.label) : trigger.kind==='resource' ? 'При изменении ресурса' : 'По внешнему сигналу';
export const runReason = (error?:string) => {
  if (/trusted policy/.test(error ?? '')) return 'Команда отклонена: проверьте параметры запуска';
  if (/owner exited/.test(error ?? '')) return 'Исполнитель завершил работу раньше времени';
  if (/effect_unconfirmed|requires reconciliation/.test(error ?? '')) return 'Связь оборвалась посреди шага, чем он закончился, неизвестно';
  if (/timeout|timed out/i.test(error ?? '')) return 'Время ожидания истекло';
  return error && /^[А-Яа-яЁё ,.!?]+$/.test(error) ? error : 'Не удалось завершить процесс';
};
const operations = new Map(Object.entries({
  'agent.ask':'Вопрос агенту', herder:'Обращение к пастуху', agent:'Работа агента', wait:'Ожидание ответа',
  sleep:'Пауза', trigger:'Запуск', phase:'Этап', branch:'Выбор пути', retry:'Повтор', receipt:'Получение результата', code:'Выполнение команды',
}));
export const stepTitle = (label:string, kind?:string) => operations.get(label) ?? (
  /^[А-Яа-яЁё][А-Яа-яЁё \d,.!?-]*$/.test(label) || /^[A-Z][a-z]+ [A-Za-z ]+$/.test(label)
    ? label : operations.get(kind ?? '') ?? 'Выполнение действия');

const statusLabel: Record<WorkflowRunStatus, string> = {
  queued: "В очереди",
  running: "Работает",
  waiting: "Ждёт",
  cancelling: "Отменяется",
  completed: "Завершён",
  failed: "Ошибка",
  cancelled: "Отменён",
  interrupted: "Прерван",
};

const formatDate = (value?: string): string => {
  if (!value) return "—";
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? new Date(parsed).toLocaleString('ru',{day:'numeric',month:'short',hour:'2-digit',minute:'2-digit'}) : value;
};

const duration = (execution?: WorkflowExecution): string => {
  if (!execution) return "—";
  const start = Date.parse(execution.startedAt);
  const finish = Date.parse(execution.finishedAt || "");
  if (!Number.isFinite(start) || !Number.isFinite(finish)) return execution.finishedAt ? "—" : "выполняется";
  const seconds = Math.max(0, Math.round((finish - start) / 1000));
  return seconds < 60 ? `${seconds} с` : `${Math.floor(seconds / 60)} мин ${seconds % 60} с`;
};

const stepLabel = (step: WorkflowStep): string => ({
  trigger: "Триггер",
  phase: "Фаза",
  agent: "Агент",
  branch: "Ветка",
  wait: "Ожидание",
  retry: "Повтор",
  receipt: "Квитанция",
  code: "Код",
}[step.kind]);

type FlowStatus = WorkflowStep["status"];
export interface FlowNode { id: string; kind: WorkflowStep["kind"] | "end"; title: string; status: FlowStatus; current: boolean; href?: string; sessionLabel?: string; x: number; y: number }
export interface FlowEdge { from: string; to: string; done: boolean; path: string }
export interface FlowLayout { nodes: FlowNode[]; edges: FlowEdge[]; width: number; height: number }
export const FLOW = { width: 300, height: 50, gap: 26, pad: 12 } as const;
const ACTIVE_RUN: WorkflowRunStatus[] = ["queued", "running", "waiting", "cancelling"];
const FINISHED_AS: Partial<Record<WorkflowRunStatus, FlowStatus>> = { completed: "completed", failed: "failed", cancelled: "failed", interrupted: "failed" };

/** Short label for a node; the full text stays in the list view and tooltip. */
export const clipLabel = (text: string, limit = 42): string => text.length <= limit ? text : `${text.slice(0, limit - 1).trimEnd()}…`;

/** Pure: steps (declared or traced) plus run status -> a start..end chain with the current step marked. */
export function flowNodes(steps: WorkflowStep[], runStatus?: WorkflowRunStatus): Array<Omit<FlowNode, "x" | "y">> {
  const actual = runStatus !== undefined;
  const body = actual ? steps.filter((step) => !step.id.startsWith("event-")) : steps.length < 2 ? steps : steps.filter((step) => step.id !== "code");
  const active = actual && ACTIVE_RUN.includes(runStatus);
  const end: FlowStatus = !actual ? "unknown" : FINISHED_AS[runStatus] ?? "pending";
  const nodes = [
    { id: "flow:start", kind: "trigger" as const, title: actual ? "Запуск" : "Старт", status: actual ? "completed" as const : "unknown" as const, current: false },
    ...body.map((step) => ({ id: step.id, kind: step.kind, title: step.label, status: step.status, current: false, href: step.session?.url, sessionLabel: step.session?.label })),
    { id: "flow:end", kind: "end" as const, title: !actual ? "Конец" : runStatus ? statusLabel[runStatus] : "", status: end, current: false },
  ];
  const current = active ? nodes.findIndex((node) => node.kind !== "end" && ["running", "waiting", "pending"].includes(node.status)) : -1;
  return nodes.map((node, index) => ({ ...node, current: index === current }));
}

/** Pure: a top-to-bottom chain layout with arrow paths between consecutive nodes. */
export function layoutFlow(nodes: Array<Omit<FlowNode, "x" | "y">>): FlowLayout {
  const step = FLOW.height + FLOW.gap;
  const placed = nodes.map((node, index) => ({ ...node, x: FLOW.pad, y: FLOW.pad + index * step }));
  const middle = FLOW.pad + FLOW.width / 2;
  const edges = placed.slice(1).map((node, index) => {
    const from = placed[index];
    return { from: from.id, to: node.id, done: from.status === "completed" && node.status !== "unknown", path: `M ${middle} ${from.y + FLOW.height} L ${middle} ${node.y - 3}` };
  });
  return { nodes: placed, edges, width: FLOW.width + FLOW.pad * 2, height: Math.max(0, placed.length * step - FLOW.gap) + FLOW.pad * 2 };
}

const FLOW_STATUS_TEXT: Record<FlowStatus, string> = { pending: "ожидает", running: "работает", waiting: "ждёт", completed: "готово", failed: "ошибка", skipped: "пропущен", unknown: "" };
const flowStatusText = (node: FlowNode): string => node.kind === "end" || node.id === "flow:start" ? "" : FLOW_STATUS_TEXT[node.status];

function FlowGraph({ steps, runStatus, title }: { steps: WorkflowStep[]; runStatus?: WorkflowRunStatus; title: string }) {
  const layout = layoutFlow(flowNodes(steps, runStatus));
  const markerId = `workflow-arrow-${React.useId()}`;
  return <svg className="workflow-flow" viewBox={`0 0 ${layout.width} ${layout.height}`} width={layout.width} role="img" aria-label={`${title}: граф из ${layout.nodes.length} узлов`}>
    <defs><marker id={markerId} viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0 L8,4 L0,8 z" /></marker></defs>
    {layout.edges.map((edge) => <path key={`${edge.from}->${edge.to}`} className={`workflow-flow-edge${edge.done ? " done" : ""}`} d={edge.path} markerEnd={`url(#${markerId})`} />)}
    {layout.nodes.map((node) => {
      const box = <g className={`workflow-flow-node workflow-flow-${node.status} workflow-flow-kind-${node.kind}${node.current ? " workflow-flow-current" : ""}`} transform={`translate(${node.x} ${node.y})`}>
        <title>{node.title}</title>
        <rect width={FLOW.width} height={FLOW.height} rx={node.kind === "trigger" || node.kind === "end" ? FLOW.height / 2 : 9} />
        <rect className="workflow-flow-bar" width="4" height={FLOW.height - 16} x="9" y="8" rx="2" />
        <text className="workflow-flow-kind" x="22" y="19">{node.kind === "end" ? "Финиш" : stepLabel({ kind: node.kind } as WorkflowStep)}</text>
        <text className="workflow-flow-title" x="22" y="37">{clipLabel(node.title)}</text>
        <text className="workflow-flow-status" x={FLOW.width - 12} y="19" textAnchor="end">{node.current ? "● сейчас" : flowStatusText(node)}</text>
      </g>;
      return node.href ? <a key={node.id} href={node.href} aria-label={node.sessionLabel} target="_blank" rel="noreferrer">{box}</a> : <React.Fragment key={node.id}>{box}</React.Fragment>;
    })}
  </svg>;
}

function StepOutline({ title, steps, actual, runStatus, compact = false }: { title: string; steps: WorkflowStep[]; actual: boolean; runStatus?: WorkflowRunStatus; compact?: boolean }) {
  return <section className="workflow-step-group" aria-label={title}>
    <div className="workflow-step-heading"><h4>{title}</h4><small>{actual ? "Фактическая трасса" : "Объявлено в TypeScript"}</small></div>
    {steps.length === 0 && !(actual && runStatus)
      ? <p className="workflow-empty-inline">Шагов пока нет.</p>
      : <><div className={compact ? "workflow-diagram-scroll" : undefined} tabIndex={compact ? 0 : undefined} role={compact ? "region" : undefined} aria-label={compact ? "Прокручиваемая схема" : undefined}><FlowGraph steps={steps} runStatus={actual ? runStatus : undefined} title={title} /></div><details className="workflow-step-list"><summary>Шаги списком</summary><ol className="workflow-graph" data-trace={actual ? "actual" : "declared"}>{steps.map((step) => <li className={`workflow-node workflow-node-${step.status}`} key={step.id}>
        <span className={`workflow-node-kind workflow-kind-${step.kind}`}>{stepLabel(step)}</span>
        <strong>{step.kind === "code" ? "Произвольный TypeScript" : step.label}</strong>
        {step.kind === "code" && <small>{step.label}</small>}
        <div className="workflow-node-state"><span>{step.status === "unknown" ? "Будет известно после запуска" : step.status}</span>{step.branch && <span>Ветка: {step.branch}</span>}</div>
        {(step.startedAt || step.finishedAt) && <small>{formatDate(step.startedAt)} → {formatDate(step.finishedAt)}</small>}
        {typeof step.retries === "number" && step.retries > 0 && <small>Повторы: {step.retries}</small>}
        {step.receipt && <small>Квитанция: {step.receipt}</small>}
        {step.session && <a className="workflow-session-link" href={step.session.url} target="_blank" rel="noreferrer">{step.session.label}</a>}
        {step.error && <p className="workflow-step-error">{step.error}</p>}
      </li>)}</ol></details></>}
  </section>;
}

export function WorkflowRunTrace({ execution }: { execution: WorkflowExecution }) {
  if (execution.inspectionLoading) return <p role="status">Загружаю инспекцию…</p>;
  if (execution.inspectionErrors?.list) return <p role="alert">Не удалось загрузить запуск: {execution.inspectionErrors.list}</p>;
  if (execution.inspectionErrors?.graph) return <p role="alert">Не удалось загрузить трассу: {execution.inspectionErrors.graph}</p>;
  const current = flowNodes(execution.steps, execution.status).find(node => node.current);
  return <>
    {ACTIVE_RUN.includes(execution.status) && <p>Текущий шаг: {current?.title ?? "пока не записан"}</p>}
    <StepOutline title="Трасса запуска" steps={execution.steps} actual runStatus={execution.status} compact />
    {execution.childSessions && <section aria-label="Дочерние сессии">
      <h4>Дочерние сессии ({execution.childSessions.length})</h4>
      {execution.childSessions.length ? <ul>{execution.childSessions.map(child => <li key={child.reference}>
        {child.url ? <a href={child.url}>{child.label}</a> : <code>{child.label}</code>}
      </li>)}</ul> : <p>Этот запуск пока не создал дочерних сессий.</p>}
    </section>}
  </>;
}

export function WorkflowInspection({ definition, execution, onRetry, includeDeclared = true }: { definition?: WorkflowDefinition; execution?: WorkflowExecution; onRetry?: () => void; includeDeclared?: boolean }) {
  const declared = declaredSteps(definition);
  return <aside className="workflow-inspection" aria-label="Инспекция workflow">
    <header><div><h3>Граф только для чтения</h3></div>{execution && <span className={`workflow-status workflow-status-${execution.status}`}>{statusLabel[execution.status]}</span>}</header>
    <p className="workflow-inspection-note">Граф строится из известных операций TypeScript и фактической трассы. Неизвестный код остаётся обычным шагом кода; менять сценарий здесь нельзя.</p>
    {(definition?.graphError || execution?.inspectionErrors?.graph || execution?.inspectionErrors?.state || execution?.inspectionErrors?.list) && onRetry && <button type="button" onClick={onRetry}>Повторить инспекцию</button>}
    {includeDeclared && (definition?.graphError ? <p role="alert">Не удалось загрузить граф: {definition.graphError}</p> : <StepOutline title="Объявленный поток" steps={declared} actual={false} />)}
    {execution && <WorkflowRunTrace execution={execution} />}
    {!execution?.inspectionLoading && !execution?.inspectionErrors?.list && <>
    {execution?.error && <div className="workflow-run-error" role="alert">{execution.error}</div>}
    <section className="workflow-state" aria-label="Состояние workflow только для чтения">
      <div className="workflow-step-heading"><h4>Сохранённые данные</h4><small>Текущее состояние процесса, секреты скрыты</small></div>
      {execution?.inspectionErrors?.state
        ? <p role="alert">Не удалось загрузить состояние: {execution.inspectionErrors.state}</p>
        : !execution?.state.length
        ? <p className="workflow-empty-inline">Сохранённых переменных нет.</p>
        : <dl>{execution.state.map((variable) => <div key={variable.key}>
          <dt><code>{variable.key}</code><strong>{variable.redactedValue}</strong></dt>
          <dd>Ревизия {variable.revision} · {variable.lastWriter} · {formatDate(variable.lastWrittenAt)}</dd>
        </div>)}</dl>}
    </section>
    </>}
  </aside>;
}

type CancelFact = {kind:"pending"|"unknown"|"refused"; original:WorkflowExecution; message?:string} | {kind:"accepted"; receipt:WorkflowExecution; message?:string};
export const cancellableWorkflowRun = (execution:WorkflowExecution):boolean => !!execution.workflowName && !!execution.id && ![".",".."].includes(execution.id) && ["queued","running","waiting"].includes(execution.status);
export function projectWorkflowCancel(run:WorkflowExecution, facts:ReadonlyMap<string,CancelFact>):WorkflowExecution {
  const fact=facts.get(run.id);
  if(fact?.kind!=="accepted" || fact.receipt.workflowName!==run.workflowName) return run;
  const receipt=fact.receipt;
  return {...run,status:receipt.status,finishedAt:receipt.finishedAt,error:receipt.error,updatedAtMs:receipt.updatedAtMs};
}
/** Settle only a fact present when this accepted list read began. Preserve terminal evidence over old reads. */
export function settleWorkflowCancels(current:ReadonlyMap<string,CancelFact>,observed:ReadonlyMap<string,CancelFact>,overview:WorkflowOverview):ReadonlyMap<string,CancelFact>{
  let next=current;
  for(const run of [...overview.activeRuns,...overview.executions]){
    const fact=current.get(run.id);
    if(!fact || fact!==observed.get(run.id) || fact.kind==="pending" || !["completed","failed","cancelled","interrupted"].includes(run.status)) continue;
    const baseline=fact.kind==="accepted"?fact.receipt:fact.original;
    if(run.workflowName!==baseline.workflowName || run.updatedAtMs===undefined || baseline.updatedAtMs===undefined || !Number.isSafeInteger(run.updatedAtMs) || run.updatedAtMs<baseline.updatedAtMs) continue;
    if(fact.kind==="accepted" && !fact.message && baseline.status===run.status && baseline.updatedAtMs===run.updatedAtMs) continue;
    next=new Map(next).set(run.id,{kind:"accepted",receipt:run});
  }
  return next;
}
function projectedCancelOverview(overview:WorkflowOverview,facts:ReadonlyMap<string,CancelFact>):WorkflowOverview {
  const rows=[...overview.activeRuns,...overview.executions].map(run=>projectWorkflowCancel(run,facts));
  return {...overview,activeRuns:rows.filter(run=>ACTIVE_RUN.includes(run.status)),executions:rows.filter(run=>!ACTIVE_RUN.includes(run.status))};
}
/** What a run is about: the hand-out items named in the prompts of its pending steps. */
export const runSubject = (execution:Pick<WorkflowExecution,'prompts'>):string =>
  workSubject((execution.prompts ?? []).map(promptItem).filter((item): item is [string,string] => !!item));
type RunGroup = {name:string; runs:WorkflowExecution[]};
const failedRun = (x:WorkflowExecution) => ['failed','interrupted'].includes(x.status);
/** Failures stay single and on top; equal finished runs (scenario, outcome, subject) share one row, newest first. */
export const finishedRunGroups = (runs:readonly WorkflowExecution[]):RunGroup[] => {
  const newest = [...runs].sort((a,b)=>Date.parse(b.startedAt)-Date.parse(a.startedAt));
  const groups = new Map<string,RunGroup>();
  for (const run of newest.filter(x=>!failedRun(x))) {
    const key = JSON.stringify([run.workflowName,run.status,runSubject(run)]);
    groups.set(key,{name:run.workflowName,runs:[...(groups.get(key)?.runs ?? []),run]});
  }
  return [...newest.filter(failedRun).map(run=>({name:run.workflowName,runs:[run]})), ...groups.values()];
};
export const runGroupCount = (count:number, last:string) => `${count} ${plural(count,'запуск','запуска','запусков')}, последний ${last}`;
export const runGroupLabel = (title:string, count:number, last:string) => `${title} · ${runGroupCount(count,last)}`;
const runGroups = (overview:WorkflowOverview) => {
  const waiting = (x:WorkflowExecution) => x.status==='waiting' && x.pendingStep!=='sleep';
  return [
    ['Сейчас идут', overview.activeRuns.filter(x=>!waiting(x))],
    ['Ждут ответа', overview.activeRuns.filter(waiting)],
    ['Последние завершённые', overview.executions],
  ] as const;
};
function ExecutionRow({ execution, selected, onSelect, cancelFact, onCancel }: { execution: WorkflowExecution; selected: boolean; onSelect: () => void; cancelFact?:CancelFact; onCancel?:()=>void }) {
  const current = execution.steps.find(x=>['running','waiting'].includes(x.status));
  const step = execution.pendingStep || current?.label;
  const failed = ['failed','interrupted'].includes(execution.status), subject = runSubject(execution);
  return <div className="wf-run"><button type="button" className={`workflow-run-row ${selected ? 'selected':''}`} aria-pressed={selected} onClick={onSelect}>
    <span><strong>{processTitle(execution.workflowName)}{subject && <span className="job-subject"><span className="job-sep"> · </span>{subject}</span>}</strong>
      {failed && <span className="wf-reason">{runReason(execution.error)}</span>}
      <span className="row-sub">{ACTIVE_RUN.includes(execution.status) ? 'С ' : ''}{formatDate(execution.startedAt)}{execution.finishedAt && ` · ${duration(execution)}`}
      {step && ` · ${stepTitle(step,current?.kind)}`}</span></span>
    <span className={`state ${failed ? 'bad':execution.status==='completed'?'ok':'wait'}`}>{statusLabel[execution.status]}</span>
  </button>{onCancel && cancellableWorkflowRun(execution) && <button type="button" className="btn stop" aria-label={`Остановить запуск ${execution.workflowName} (${execution.id})`} disabled={cancelFact?.kind==="pending"||cancelFact?.kind==="accepted"} onClick={onCancel}>Остановить</button>}
    {cancelFact?.message && <div role="alert">{cancelFact.kind==='refused'?'Сервер отклонил отмену':cancelFact.message.split(':')[0]}
      <details><summary>Подробности</summary>{cancelFact.message}</details></div>}</div>;
}

/** Equal finished runs as one row; a press shows each run. */
function RunGroupRow({ group, children }: { group: RunGroup; children: React.ReactNode }) {
  const [open, setOpen] = React.useState(false);
  const last = group.runs[0], at = Date.parse(last.finishedAt ?? last.startedAt);
  const clock = new Date(at).toDateString() === new Date().toDateString() ? new Date(at).toLocaleTimeString('ru', {hour:'2-digit', minute:'2-digit'}) : formatDate(last.finishedAt ?? last.startedAt);
  const title = [processTitle(group.name), runSubject(last)].filter(Boolean).join(' · ');
  return <div className="wf-group"><button type="button" className="workflow-run-row" aria-expanded={open} aria-label={runGroupLabel(title, group.runs.length, clock)} onClick={() => setOpen(!open)}>
    <span><strong>{title}</strong><span className="row-sub">{runGroupCount(group.runs.length, clock)} · {open ? 'скрыть' : 'показать все'}</span></span>
    <span className={`state ${last.status === 'completed' ? 'ok' : ''}`}>{statusLabel[last.status]}</span>
  </button>{open && children}</div>;
}

function ResourceTriggerFacts({ automation }: { automation: WorkflowAutomation }) {
  if (automation.trigger.kind !== "resource") return null;
  const state = automation.trigger.resource;
  return <dl className="workflow-resource-facts">
    {state.mode && <div><dt>Режим</dt><dd>Режим: {state.mode}</dd></div>}
    {state.status && <div><dt>Статус</dt><dd>Статус: {state.status}</dd></div>}
    {state.armedWaits !== undefined && <div><dt>Ожидания</dt><dd>Ожиданий вооружено: {state.armedWaits}</dd></div>}
    {state.subscriptionState && <div><dt>Подписка</dt><dd>Подписка: {state.subscriptionState}</dd></div>}
    {state.linkedRun && <div><dt>Запуск</dt><dd>Связанный запуск: {state.linkedRun.id} · {state.linkedRun.status}</dd></div>}
  </dl>;
}

export interface WorkflowWorkspaceProps {
  overview: WorkflowOverview;
  definition?: WorkflowDefinition;
  initialSection?: WorkflowSection;
  selectedExecution?: WorkflowExecution;
  draftName?: string;
  draftSource?: string;
  creating?: boolean;
  busy?: boolean;
  operationError?: string;
  writeRefreshWarning?: string;
  pendingStart?: PendingStart; pendingNames?: ReadonlyMap<string, PendingStart>;
  onRetryStart?: () => void;
  onSectionChange?: (section: WorkflowSection) => void;
  onSelectDefinition?: (name: string) => void;
  onReloadDefinition?: () => void;
  onDraftNameChange?: (name: string) => void;
  onDraftSourceChange?: (source: string) => void;
  onCreate?: () => void;
  onSave?: () => void;
  onRetryInspection?: () => void;
  onDelete?: () => void;
  onRun?: (name?:string) => void;
  archive?: WorkflowDefinitionSummary[];
  onArchive?: () => void;
  onKeep?: (item:WorkflowDefinitionSummary) => void;
  onToggleAutomation?: (automation: WorkflowAutomation) => void;
  onEnableAutomationSchedule?: (automation: WorkflowAutomation) => void;
  onSelectExecution?: (execution: WorkflowExecution) => void;
  cancelFacts?:ReadonlyMap<string,CancelFact>; onCancelExecution?:(execution:WorkflowExecution)=>void;
}

export function WorkflowWorkspace({
  overview,
  definition,
  initialSection = "active",
  selectedExecution,
  draftName,
  draftSource,
  creating = false,
  busy = false,
  operationError, writeRefreshWarning, pendingStart, pendingNames, onRetryStart,
  onSectionChange,
  onSelectDefinition,
  onReloadDefinition,
  onDraftNameChange,
  onDraftSourceChange,
  onCreate,
  onSave,
  onRetryInspection,
  onDelete,
  onRun, archive, onArchive, onKeep,
  onToggleAutomation,
  onEnableAutomationSchedule,
  onSelectExecution, cancelFacts, onCancelExecution,
}: WorkflowWorkspaceProps) {
  const [localSection, setLocalSection] = React.useState<WorkflowSection>(initialSection);
  const [localExecution, setLocalExecution] = React.useState<WorkflowExecution | undefined>(selectedExecution ?? overview.activeRuns[0] ?? overview.executions[0]);
  React.useEffect(() => { if (selectedExecution) setLocalExecution(selectedExecution); }, [selectedExecution]);
  const section = localSection === 'executions' ? 'active' : localSection;
  const [query,setQuery] = React.useState('');
  const [opened,setOpened] = React.useState(!!definition || creating);
  const [runOpen,setRunOpen] = React.useState(!!selectedExecution?.inspectionErrors && initialSection!=="definitions");
  const detail = React.useRef<HTMLElement>(null);
  React.useEffect(()=>{ if (runOpen || opened) detail.current?.scrollIntoView({block:'nearest'}); },[runOpen,opened,definition?.name]);
  const chooseSection = (next: WorkflowSection) => { setRunOpen(false); setLocalSection(next); onSectionChange?.(next); };
  const chooseExecution = (execution: WorkflowExecution) => { setRunOpen(true); setLocalExecution(execution); onSelectExecution?.(execution); };
  const inspectedExecution = localExecution ?? overview.activeRuns[0] ?? overview.executions[0];
  const source = draftSource ?? definition?.source ?? "";
  const name = draftName ?? definition?.name ?? "";
  const definitionRun = definition && inspectedExecution?.workflowName === definition.name ? inspectedExecution : undefined;
  const definitionsNotice = workflowBlockMessage(overview.listStatus, "definitions", overview.definitions.length > 0);
  const automationsNotice = workflowBlockMessage(overview.listStatus, "automations", overview.automations.length > 0);
  const runsNotice = workflowBlockMessage(overview.listStatus, "runs", overview.executions.length + overview.activeRuns.length > 0);
  const noticeRole = (block: WorkflowListBlock) => overview.listStatus?.[block] === "failed" ? "alert" : "status";

  const runs = [...overview.activeRuns,...overview.executions];
  const visible = scenarioRows(overview.definitions,query);
  const showScenario = opened && (definition || creating);
  const runRow = (execution:WorkflowExecution) => <ExecutionRow key={execution.id} execution={execution} selected={runOpen && inspectedExecution?.id===execution.id}
      onSelect={()=>chooseExecution(execution)} cancelFact={cancelFacts?.get(execution.id)} onCancel={onCancelExecution && (()=>onCancelExecution(execution))} />;
  const rows = (items:WorkflowExecution[]) => <div className="rows">{items.map(runRow)}</div>;
  const groups = runGroups(overview);
  const scenarios = (items:WorkflowDefinitionSummary[], archived=false) => <div className="rows">{items.map(item=>{
    const last = overview.executions.find(x=>x.workflowName===item.name);
    const triggers = overview.automations.filter(a=>a.workflowName===item.name && a.enabled && !a.archived);
    const description = item.description?.split(/(?<=[.!?])\s/)[0] ?? descriptionOf(definition?.name===item.name ? definition.source : undefined);
    return <div className="row-top" key={item.name}><div>
      {archived ? <strong>{processTitle(item.name)}</strong> : <button className="wf-link" disabled={busy} onClick={()=>{setOpened(true);onSelectDefinition?.(item.name)}}>{processTitle(item.name)}</button>}
      {description && <div>{description}</div>}
      <div className="row-sub">{triggers.map(triggerText).join(' · ') || (automationsNotice || 'Вручную')} · {last ? statusLabel[last.status] : 'Нет результата'}</div>
      {!archived && item.kind==='temporary' && <div className="row-sub">{lifetime(item.expires)} <button className="wf-link" disabled={busy} onClick={()=>onKeep?.(item)}>Оставить насовсем</button></div>}
    </div>{archived ? <button className="btn" title="Вернуть насовсем" disabled={busy} onClick={()=>onKeep?.(item)}>Вернуть</button> :
      <button className="btn" disabled={busy || pendingNames?.has(item.name)} onClick={()=>onRun?.(item.name)}>Запустить</button>}</div>;
  })}</div>;
  return <div className="workflow-page">
    <nav className="tabs" aria-label="Разделы процессов">{([['active','Запуски'],['definitions','Сценарии'],['automations','Запускаются сами']] as const).map(([id,label])=>
      <button type="button" key={id} aria-current={section===id?'page':undefined} onClick={()=>chooseSection(id)}>{label}</button>)}</nav>
    {operationError && <div className="workflow-operation-error" role="alert">Не удалось выполнить действие. <details><summary>Подробности</summary>{operationError}</details></div>}
    {writeRefreshWarning && <div className="workflow-operation-error" role="alert">{writeRefreshWarning.split(":")[0]}<details><summary>Подробности</summary>{writeRefreshWarning}</details></div>}
    {pendingStart && <div className="workflow-operation-error" role={pendingStart.reason ? 'alert' : 'status'}>
      Запуск принят: {statusLabel[pendingStart.status]} (при принятии), {pendingStart.reason ? 'сведения не загрузились' : 'загружаю сведения…'}
      {pendingStart.reason && <button type="button" disabled={busy} onClick={onRetryStart}>Повторить чтение запуска</button>}
      <details><summary>Подробности</summary>{pendingStart.run_id} {pendingStart.reason}</details>
    </div>}

    {runOpen && inspectedExecution && <section ref={detail} className="card wf-detail">
      <button className="btn" onClick={()=>setRunOpen(false)}>← Назад</button>
      <h3 className="section-title">{processTitle(inspectedExecution.workflowName)} · {statusLabel[inspectedExecution.status]}</h3>
      <p>{formatDate(inspectedExecution.startedAt)} · {duration(inspectedExecution)}</p>
      {inspectedExecution.error && <p className="wf-reason">{runReason(inspectedExecution.error)}</p>}
      <p>В чате: <code>/workflow {inspectedExecution.id}</code></p>
      <WorkflowInspection definition={definition?.name===inspectedExecution.workflowName?definition:undefined} execution={inspectedExecution} onRetry={onRetryInspection} includeDeclared={false}/>
    </section>}
    <div className={runOpen?'wf-list wf-behind':'wf-list'}>
    {section==='definitions' && !showScenario ? <section className="card">
      <div className="row-top"><input className="field" type="search" placeholder="Найти сценарий" aria-label="Найти сценарий" value={query} onChange={e=>setQuery(e.target.value)}/>
      <button className="btn" disabled={busy} onClick={()=>{setOpened(true);onCreate?.()}}>Создать</button></div>
      {definitionsNotice && <p role={noticeRole('definitions')}>{definitionsNotice}</p>}
      {!visible.length && !definitionsNotice && <p className="empty">Сценариев не найдено</p>}
      {scenarios(visible)}
      <details onToggle={e=>{if(e.currentTarget.open && overview.archived) onArchive?.()}}><summary>Архив · {overview.archived ?? 0}</summary>
        {!overview.archived ? 'Архив пуст' : archive ? scenarios(scenarioRows(archive,query),true) : operationError ? 'Закройте архив и откройте снова' : 'Загружаю…'}</details>
    </section> : section==='definitions' ? <section ref={runOpen ? undefined : detail} className="card">
      <button className="btn" onClick={()=>setOpened(false)}>← Все сценарии</button>
      <h3 className="section-title">{creating?'Новый сценарий':processTitle(name)}</h3>
      {definition && <><button className="btn" disabled={busy || !!pendingStart} onClick={()=>onRun?.()}>Запустить</button>
      <p>{descriptionOf(definition.source)}</p>
      <h4>Шаги</h4>{declaredSteps(definition).length ? <ol>{declaredSteps(definition).map(step=><li key={step.id}>{stepTitle(step.label,step.kind)}</li>)}</ol> : <p>Нет сведений о шагах</p>}</>}
      <details className="wf-technical" open={creating || undefined}><summary>Подробности</summary>
      <div className="workflow-definition-toolbar">
        <label className="workflow-definition-picker"><span>Сценарий</span>
          <select aria-label="Сценарий" value={creating ? "" : definition?.name ?? ""} disabled={busy || !overview.definitions.length} onChange={(event) => onSelectDefinition?.(event.target.value)}>
            <option value="" disabled>{creating ? "Новый сценарий" : overview.definitions.length ? "Выберите сценарий" : "Нет сохранённых сценариев"}</option>
            {overview.definitions.map((item) => <option key={item.name} value={item.name}>{item.name}</option>)}
          </select>
        </label>
        <button type="button" className="quiet-button" disabled={busy} onClick={onCreate}>Создать</button>
      </div>
      {definitionsNotice && <p className="workflow-inspection-note" role={noticeRole("definitions")}>{definitionsNotice}</p>}
      <div className="wf-tools"><section className="workflow-diagram workflow-inspection" aria-label="Схема workflow">
        <header><h3>Схема</h3></header>
        {definition?.graphError ? <div className="workflow-step-group"><p role="alert">Не удалось загрузить граф: {definition.graphError}</p>{onRetryInspection && <button type="button" className="quiet-button" disabled={busy} onClick={onRetryInspection}>Повторить</button>}</div>
          : definition ? <StepOutline title="Объявленный поток" steps={declaredSteps(definition)} actual={false} compact />
          : <p className="workflow-inspection-note">{creating ? "Схема появится после сохранения сценария." : definitionsNotice || "Выберите или создайте сценарий."}</p>}
      </section>
      <section className="workflow-editor" aria-label="Редактор TypeScript workflow">
        <div className="workflow-panel-heading"><h3>Код TypeScript</h3>{definition && !creating && <small>Ревизия {definition.revision}</small>}</div>
        {creating && <label className="workflow-name-field">Имя<input value={name} disabled={busy} onChange={(event) => onDraftNameChange?.(event.target.value)} placeholder="review-release" /></label>}
        <label className="workflow-code-field"><span>Код workflow</span><textarea spellCheck={false} aria-label="Код workflow на TypeScript" value={source} disabled={(!definition && !creating) || busy} onChange={(event) => onDraftSourceChange?.(event.target.value)} /></label>
        {definition?.graphRevisionConflict && onReloadDefinition && <button type="button" disabled={busy} onClick={onReloadDefinition}>Перечитать определение, не сбрасывая черновик</button>}
        <div className="workflow-editor-actions"><button type="button" className="primary-button" disabled={busy || (!definition && !creating) || !name.trim() || !source.trim()} onClick={onSave}>{busy ? "Сохраняю…" : "Сохранить"}</button><button type="button" className="quiet-button" disabled={busy || creating || !definition || !!pendingStart} onClick={()=>onRun?.()}>Запустить вручную</button><button type="button" className="danger-button" disabled={busy || creating || !definition} onClick={onDelete}>Удалить</button></div>
      </section>
      </div>{definitionRun && <details className="workflow-run-extras"><summary>Трасса и состояние запуска</summary><WorkflowInspection execution={definitionRun} onRetry={onRetryInspection} includeDeclared={false} /></details>}
      </details>
      {definition && <><h4>Запуски</h4>{rows(runs.filter(x=>x.workflowName===name))}</>}
    </section> : section==='automations' ? <section className="card">
      {automationsNotice ? <p role={noticeRole('automations')}>{automationsNotice}</p> : !overview.automations.length && <p className="empty">Автоматизаций нет</p>}
      <div className="rows">{overview.automations.map(automation=><article key={automation.id}>
        <div className="row-top"><strong>{processTitle(automation.workflowName)}</strong>
          <button className="btn" role="switch" aria-checked={automation.enabled} aria-label={`${automation.enabled ? 'Выключить':'Включить'} ${automation.workflowName}`} disabled={busy} onClick={()=>onToggleAutomation?.(automation)}>{automation.enabled?'Включено':'Выключено'}</button></div>
        <div className="row-sub">{triggerText(automation)}{automation.archived ? ' · В архиве, запуск приостановлен' : automation.enabled && automation.nextRunAt && ` · Следующий запуск ${formatDate(automation.nextRunAt)}`}</div>
        {automation.diagnostic && <p role="alert">Не удалось настроить запуск</p>}
        {automationUpdate(automation, 'enableSchedule') && <button className="btn" disabled={busy} onClick={()=>onEnableAutomationSchedule?.(automation)}>Включить расписание</button>}
        <details><summary>Подробности</summary>{automation.workflowName} · {automation.trigger.kind==='resource'?'Ресурс':automation.trigger.kind} · {automation.trigger.label} · ревизия {automation.revision} · Обновлено {formatDate(automation.updatedAt)}
          <ResourceTriggerFacts automation={automation}/>{automation.diagnostic}</details>
      </article>)}</div>
    </section> : <>
      {runsNotice && <p role={noticeRole('runs')}>{runsNotice}</p>}
      {Array.from(cancelFacts?.values() ?? []).map(fact=> fact.kind==='accepted' && fact.message && !ACTIVE_RUN.includes(fact.receipt.status) &&
        <div className="workflow-operation-error" key={fact.receipt.id} role="alert">{processTitle(fact.receipt.workflowName)}: {statusLabel[fact.receipt.status]}. Не удалось обновить список
          <details><summary>Подробности</summary>{fact.receipt.id} · {fact.message}</details></div>)}
      {!runsNotice && groups.map(([label,items],i)=><section className="card" key={label} aria-label={['Активные запуски','Ждут ответа','История запусков'][i]}>
        <h3 className="section-title">{label} · {items.length}</h3>{i < 2 ? rows(items) : <div className="rows">{finishedRunGroups(items).map(group => group.runs.length === 1
          ? runRow(group.runs[0])
          : <RunGroupRow key={group.runs[0].id} group={group}>{rows(group.runs)}</RunGroupRow>)}</div>}
      </section>)}
    </>}</div>
  </div>;
}

type WorkflowWriteReceipt = {kind: "saved" | "deleted"; value: WorkflowDefinition} | {kind: "automation"; value: WorkflowAutomation};
export function matchesWorkflowSave(saved: WorkflowDefinition, name: string, source: string, previous?: WorkflowDefinition): boolean {
  return saved.name === name && saved.source === source && Number.isSafeInteger(saved.revision) && saved.revision > 0
    && (!previous || saved.revision > previous.revision || saved.revision === previous.revision && source === previous.source);
}
export function matchesWorkflowDelete(removed: WorkflowDefinition, previous: WorkflowDefinition): boolean {
  return removed.name === previous.name && removed.revision === previous.revision && removed.source === previous.source;
}
export function matchesWorkflowAutomation(saved: WorkflowAutomation, previous: WorkflowAutomation, enabled: boolean): boolean {
  return saved.id === previous.id && saved.workflowName === previous.workflowName && saved.enabled === enabled
    && Number.isSafeInteger(saved.revision) && saved.revision === previous.revision + 1;
}
/** Project only facts confirmed by the existing owner's exact write receipt. */
export function projectWorkflowWrite(current: WorkflowOverview, receipt: WorkflowWriteReceipt): WorkflowOverview {
  if (receipt.kind === "automation") {
    return {...current, automations: current.automations.map(row => row.id === receipt.value.id && row.revision <= receipt.value.revision ? receipt.value : row)};
  }
  const {name, revision, updatedAt} = receipt.value;
  if (current.definitions.some(row => row.name === name && row.revision > revision)) return current;
  const definitions = current.definitions.filter(row => row.name !== name);
  if (receipt.kind === "deleted") return {...current, definitions, automations: current.automations.filter(row => row.workflowName !== name)};
  return {...current, definitions: [...definitions,{name,revision,updatedAt}].sort((a,b)=>a.name.localeCompare(b.name))};
}

const defaultClient = createWorkflowClient();
export function WorkflowScreen({ client = defaultClient }: { client?: WorkflowClient }) {
  const [overview, setOverview] = React.useState<WorkflowOverview>(LOADING_OVERVIEW);
  const [definition, setDefinition] = React.useState<WorkflowDefinition>();
  const [draftName, setDraftName] = React.useState("");
  const [draftSource, setDraftSource] = React.useState("");
  const [creating, setCreating] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState("");
  const [operationError, setOperationError] = React.useState("");
  const [writeRefreshWarning, setWriteRefreshWarning] = React.useState("");
  const [selectedExecution, setSelectedExecution] = React.useState<WorkflowExecution>();
  const [acceptedStarts, setAcceptedStarts] = React.useState<Map<string, PendingStart>>(() => new Map());
  const cancelRef=React.useRef(new Map<string,CancelFact>());
  const [cancelFacts,setCancelFacts]=React.useState<ReadonlyMap<string,CancelFact>>(cancelRef.current);
  const recordCancel=(id:string,fact:CancelFact)=>{cancelRef.current=new Map(cancelRef.current).set(id,fact);setCancelFacts(cancelRef.current);};
  const publishRead=(observed:ReadonlyMap<string,CancelFact>,next:WorkflowOverview)=>({next,publish:()=>{const settled=settleWorkflowCancels(cancelRef.current,observed,next);if(settled!==cancelRef.current){cancelRef.current=new Map(settled);setCancelFacts(cancelRef.current);}setOverview(current=>mergeWorkflowOverview(current,next));}});
  const readOverview=async(id?:string,onPartial?:(overview:WorkflowOverview)=>void,allowPartial=false)=>{
    const observed=cancelRef.current;
    const finish=(next:WorkflowOverview)=>{const messages=Object.values(next.listErrors??{});if(!allowPartial&&messages.length)throw new Error(messages[0]);return publishRead(observed,next);};
    if(onPartial)return finish(await client.list(id,onPartial));
    const next=await client.list(id);
    return finish(next);
  };
  const selectionVersion = React.useRef(0);
  const loadRequest = React.useRef(0);
  const graphRequest = React.useRef(0);
  const executionRequest = React.useRef(0);
  const runAttempt = React.useRef<{ name: string; key: string } | undefined>(undefined);
  const retryGraph = async (current: WorkflowDefinition) => {
    const version = selectionVersion.current;
    const request = ++graphRequest.current;
    let graph: WorkflowDefinition["graph"];
    let graphError: string | undefined;
    let graphRevisionConflict = current.graphRevisionConflict;
    try {
      const refreshed = await client.getDefinition(current.name);
      if (refreshed.revision === current.revision) {
        graph = refreshed.graph;
        graphError = refreshed.graphError;
        graphRevisionConflict = false;
      } else {
        graphError = "Ревизия изменилась. Перечитайте определение перед сохранением.";
        graphRevisionConflict = true;
      }
    } catch (cause) {
      graphError = cause instanceof Error ? cause.message : "Не удалось загрузить граф";
    }
    if (version !== selectionVersion.current || request !== graphRequest.current) return;
    setDefinition((value) => value?.name === current.name && value.revision === current.revision ? { ...value, graph, graphError, graphRevisionConflict } : value);
  };

  const openDefinition = React.useCallback(async (name: string, keepDraft = false) => {
    const version = ++selectionVersion.current;
    const next = await client.getDefinition(name);
    if (version !== selectionVersion.current) return;
    setDefinition(next); setDraftName(next.name); if (!keepDraft) setDraftSource(next.source); setCreating(false);
  }, [client]);
  const load = React.useCallback(async () => {
    const request = ++loadRequest.current;
    setError("");
    try {
      const {next,publish} = await readOverview(undefined, (partial) => {
        if (request !== loadRequest.current) return;
        setOverview(current => mergeWorkflowOverview(current, partial));
      }, true);
      if (request !== loadRequest.current) return;
      publish();
      setSelectedExecution((current) => [...next.activeRuns, ...next.executions].find((run) => run.id === current?.id) ?? next.activeRuns[0] ?? next.executions[0]);
    } catch (cause) { setError(cause instanceof Error ? cause.message : "Не удалось загрузить workflows"); }
  }, [client]);
  React.useEffect(() => { void load(); }, []);
  React.useEffect(() => {
    if (selectedExecution?.inspectionLoading) return;
    let active = true;
    let pending = false;
    const timer = window.setInterval(async () => {
      if (pending) return;
      pending = true;
      const request = executionRequest.current;
      try {
        const {next,publish} = await readOverview(selectedExecution?.id);
        if (active && request === executionRequest.current) {
          publish(); setWriteRefreshWarning("");
          setSelectedExecution((current) => [...next.activeRuns, ...next.executions].find((run) => run.id === current?.id) ?? next.activeRuns[0] ?? next.executions[0]);
        }
      } catch { /* Keep the last snapshot; the next refresh will retry. */ }
      finally { pending = false; }
    }, 10000);
    return () => { active = false; clearInterval(timer); };
  }, [client, selectedExecution?.id, selectedExecution?.inspectionLoading]);

  const operate = async (operation: () => Promise<void>) => {
    setBusy(true); setOperationError("");
    try { await operation(); }
    catch (cause) { setOperationError(cause instanceof Error ? cause.message : "Операция не выполнена"); }
    finally { setBusy(false); }
  };
  const projectWrite = (receipt: WorkflowWriteReceipt) => { ++executionRequest.current; setOverview(current => projectWorkflowWrite(current, receipt)); };
  const refreshConfirmedWrite = async (label: string) => {
    const request = ++executionRequest.current;
    try { const {publish} = await readOverview(); if (request === executionRequest.current) { publish(); setWriteRefreshWarning(""); } }
    catch (cause) { if (request === executionRequest.current) setWriteRefreshWarning(`${label}. Не удалось обновить список: ${cause instanceof Error ? cause.message : String(cause)}`); }
  };
  const save = () => operate(async () => {
    if (!creating && !definition) return;
    ++graphRequest.current;
    const version = selectionVersion.current, name = creating ? draftName.trim() : definition!.name, previous = creating ? undefined : definition;
    const saved = creating
      ? await client.createDefinition({ name, source: draftSource })
      : await client.updateDefinition(name, { source: draftSource, expectedRevision: definition!.revision });
    if (!matchesWorkflowSave(saved,name,draftSource,previous)) throw new Error("Не удалось подтвердить квитанцию сохранения сценария");
    projectWrite({kind:"saved",value:saved});
    if (version === selectionVersion.current) { setDefinition(saved); setDraftName(saved.name); setDraftSource(saved.source); setCreating(false); }
    try {
      const refreshed = await client.getDefinition(saved.name);
      if (version === selectionVersion.current && refreshed.name === saved.name && refreshed.revision === saved.revision) setDefinition(refreshed);
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      if (version === selectionVersion.current) setDefinition(current => current?.name === saved.name && current.revision === saved.revision ? {...current,graphError:message} : current);
      setOperationError(`Сценарий сохранён. Не удалось перечитать определение: ${message}`); return;
    }
    await refreshConfirmedWrite("Сценарий сохранён");
  });
  const remove = () => {
    if (!definition || !window.confirm(`Удалить сценарий «${definition.name}»?`)) return;
    const version = selectionVersion.current;
    void operate(async () => {
      const removed = await client.deleteDefinition(definition.name, definition.revision);
      if (!matchesWorkflowDelete(removed,definition)) throw new Error("Не удалось подтвердить квитанцию удаления сценария");
      projectWrite({kind:"deleted",value:removed});
      if (version === selectionVersion.current) { selectionVersion.current += 1; setDefinition(undefined); setDraftName(""); setDraftSource(""); }
      await refreshConfirmedWrite("Сценарий удалён");
    });
  };
  const rememberStart = (name: string, receipt: PendingStart) => setAcceptedStarts(current => new Map(current).set(name, receipt));
  const clearStart = (name: string, id: string) => setAcceptedStarts(current => {
    if (current.get(name)?.run_id !== id) return current;
    const next = new Map(current); next.delete(name); return next;
  });
  const readAcceptedStart = async (name: string, receipt: WorkflowStartReceipt) => {
    const {next,publish} = await readOverview(receipt.run_id);
    const inspected = [...next.activeRuns, ...next.executions].find(run => run.id === receipt.run_id && run.workflowName === name);
    if (!inspected) throw new Error("Запуск отсутствует в списке");
    ++executionRequest.current; setSelectedExecution(inspected); publish(); clearStart(name, receipt.run_id);
  };
  const startFailure = (name: string, receipt: WorkflowStartReceipt, cause: unknown) => setAcceptedStarts(current => {
    if (current.get(name)?.run_id !== receipt.run_id) return current;
    return new Map(current).set(name, { ...receipt, reason: cause instanceof Error ? cause.message || "Не удалось загрузить запуск" : "Не удалось загрузить запуск" });
  });
  const [archive,setArchive] = React.useState<WorkflowDefinitionSummary[]>();
  const [startedName,setStartedName] = React.useState<string>();
  const run = (name=definition?.name) => {
    if (!name || acceptedStarts.has(name)) return;
    setStartedName(name);
    const attempt = runAttempt.current?.name === name ? runAttempt.current : { name, key: crypto.randomUUID() };
    runAttempt.current = attempt;
    void operate(async () => {
      let receipt: WorkflowStartReceipt | undefined;
      try {
        const execution = await client.run(name, {}, attempt.key, accepted => { receipt = accepted; rememberStart(name, accepted); if (runAttempt.current === attempt) runAttempt.current = undefined; });
        if (receipt) await readAcceptedStart(name, receipt);
        else { const {next,publish} = await readOverview(execution.id); runAttempt.current = undefined; setSelectedExecution([...next.activeRuns, ...next.executions].find(run => run.id === execution.id) ?? execution); publish(); }
      } catch (cause) { if (!receipt) throw cause; startFailure(name, receipt, cause); }
    });
  };
  const retryStart = () => {
    const name = startedName, receipt = name ? acceptedStarts.get(name) : undefined;
    if (!name || !receipt || busy) return;
    void operate(async () => { try { await readAcceptedStart(name, receipt); } catch (cause) { startFailure(name, receipt, cause); } });
  };
  const changeAutomation = (automation: WorkflowAutomation, action: WorkflowAutomationAction) => {
    const update = automationUpdate(automation, action);
    if (!update) return;
    void operate(async () => {
      const result = await client.setAutomationEnabled(automation.id, update);
      if (!matchesWorkflowAutomation(result,automation,update.enabled)) throw new Error("Не удалось подтвердить квитанцию изменения автоматизации");
      projectWrite({kind:"automation",value:result});
      const failure = scheduleFailure(result, update.enabled);
      if (failure) setOperationError(failure);
      await refreshConfirmedWrite("Настройка автоматизации сохранена");
    });
  };
  const inspectExecution = async (execution: WorkflowExecution) => {
    const request = ++executionRequest.current;
    setSelectedExecution({ ...execution, inspectionLoading: true, inspectionErrors: undefined });
    try {
      const {next,publish} = await readOverview(execution.id);
      if (request !== executionRequest.current) return;
      publish();
      const inspected = [...next.activeRuns, ...next.executions].find((run) => run.id === execution.id);
      if (!inspected) throw new Error("Запуск отсутствует в списке");
      setSelectedExecution(inspected);
    } catch (cause) {
      if (request !== executionRequest.current) return;
      setSelectedExecution({ ...execution, inspectionLoading: false, inspectionErrors: { list: cause instanceof Error ? cause.message : "Не удалось загрузить запуск" } });
    }
  };
  const cancelExecution = async (execution:WorkflowExecution)=>{
    const prior=cancelRef.current.get(execution.id);
    if(!cancellableWorkflowRun(execution) || prior && prior.kind!=="refused" && prior.kind!=="unknown" || !window.confirm(`Отменить запуск сценария «${execution.workflowName}»?`)) return;
    recordCancel(execution.id,{kind:"pending",original:execution});
    let receipt:WorkflowExecution;
    try { receipt=await client.cancel(execution); }
    catch(cause) {
      const refused=cause instanceof Error && (cause as Error & {refused?:boolean}).refused===true;
      const reason=cause instanceof Error?cause.message:String(cause);
      recordCancel(execution.id,{kind:refused?"refused":"unknown",original:execution,message:refused?reason:`Исход отмены неизвестен: ${reason}`});return;
    }
    recordCancel(execution.id,{kind:"accepted",receipt});
    const request=executionRequest.current;
    try {const {publish}=await readOverview();if(request===executionRequest.current)publish();}
    catch(cause){const fact=cancelRef.current.get(execution.id);if(fact?.kind==="accepted"&&fact.receipt===receipt)recordCancel(execution.id,{kind:"accepted",receipt,message:`Не удалось обновить список: ${cause instanceof Error?cause.message:String(cause)}`});}
  };
  const retryInspection = () => {
    if (!busy && definition?.graphError) void retryGraph(definition);
    if (selectedExecution?.inspectionErrors) void inspectExecution(selectedExecution);
  };

  const canLeaveDraft = () => {
    const dirty = creating
      ? draftName.trim() !== "" || draftSource !== NEW_WORKFLOW_SOURCE
      : definition !== undefined && draftSource !== definition.source;
    return !dirty || window.confirm("В коде сценария есть несохранённые изменения. Отбросить их?");
  };

  if (error) return <div className="workflow-page-state workflow-page-error" role="alert"><strong>Не удалось открыть рабочие процессы</strong><span>{error}</span><button type="button" className="quiet-button" onClick={() => void load()}>Повторить</button></div>;
  return <WorkflowWorkspace overview={projectedCancelOverview(overview,cancelFacts)} definition={definition} selectedExecution={selectedExecution && projectWorkflowCancel(selectedExecution,cancelFacts)} cancelFacts={cancelFacts} onCancelExecution={execution=>void cancelExecution(execution)} draftName={draftName} draftSource={draftSource} creating={creating} busy={busy} operationError={operationError} writeRefreshWarning={writeRefreshWarning} archive={archive} onArchive={()=>void operate(async()=>setArchive(await client.archive?.()))}
    onKeep={item=>void operate(async()=>{
      if (!client.keep) return;
      await client.keep(item);
      setArchive(current=>current?.filter(x=>x.name!==item.name));
      await refreshConfirmedWrite('Сценарий сохранён');
    })} pendingNames={acceptedStarts} pendingStart={startedName ? acceptedStarts.get(startedName) : undefined} onRetryStart={retryStart}
    onSelectDefinition={(name) => {
      if (name === definition?.name) { setStartedName(name); return; }
      if (!name || !canLeaveDraft()) return;
      setStartedName(name); void operate(() => openDefinition(name));
    }}
    onReloadDefinition={() => { if (definition) void operate(() => openDefinition(definition.name, true)); }}
    onDraftNameChange={setDraftName} onDraftSourceChange={setDraftSource}
    onCreate={() => { if (!canLeaveDraft()) return; selectionVersion.current += 1; setCreating(true); setDefinition(undefined); setDraftName(""); setDraftSource(NEW_WORKFLOW_SOURCE); setOperationError(""); }}
    onSave={() => void save()} onRetryInspection={retryInspection} onDelete={remove} onRun={run}
    onToggleAutomation={(automation) => changeAutomation(automation, "toggle")}
    onEnableAutomationSchedule={(automation) => changeAutomation(automation, "enableSchedule")}
    onSelectExecution={(execution) => void inspectExecution(execution)} />;
}
