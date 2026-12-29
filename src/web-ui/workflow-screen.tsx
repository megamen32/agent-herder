import * as React from "react";
import {
  createWorkflowClient,
  type WorkflowAutomation,
  type WorkflowClient,
  type WorkflowDefinition,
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

const sectionLabels: Record<WorkflowSection, string> = {
  definitions: "Определения",
  automations: "Автоматизации",
  executions: "История запусков",
  active: "Активные запуски",
};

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
  return Number.isFinite(parsed) ? new Date(parsed).toLocaleString() : value;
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
export interface FlowNode { id: string; kind: WorkflowStep["kind"] | "end"; title: string; status: FlowStatus; current: boolean; href?: string; x: number; y: number }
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
    ...body.map((step) => ({ id: step.id, kind: step.kind, title: step.session ? `${step.label} · ${step.session.label}` : step.label, status: step.status, current: false, href: step.session?.url })),
    { id: "flow:end", kind: "end" as const, title: !actual ? "Конец" : runStatus ? statusLabel[runStatus] : "", status: end, current: false },
  ];
  const current = active ? nodes.findIndex((node) => ["running", "waiting", "pending"].includes(node.status)) : -1;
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
  const markerId = `workflow-arrow-${runStatus ? "run" : "declared"}`;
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
      return node.href ? <a key={node.id} href={node.href} target="_blank" rel="noreferrer">{box}</a> : <React.Fragment key={node.id}>{box}</React.Fragment>;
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
        {step.session && <a className="workflow-session-link" href={step.session.url} target="_blank" rel="noreferrer">{step.session.label} ↗</a>}
        {step.error && <p className="workflow-step-error">{step.error}</p>}
      </li>)}</ol></details></>}
  </section>;
}

export function WorkflowInspection({ definition, execution, onRetry, includeDeclared = true }: { definition?: WorkflowDefinition; execution?: WorkflowExecution; onRetry?: () => void; includeDeclared?: boolean }) {
  const declared = declaredSteps(definition);
  return <aside className="workflow-inspection" aria-label="Инспекция workflow">
    <header><div><span className="eyebrow">INSPECTION</span><h3>Граф только для чтения</h3></div>{execution && <span className={`workflow-status workflow-status-${execution.status}`}>{statusLabel[execution.status]}</span>}</header>
    <p className="workflow-inspection-note">Граф строится из известных операций TypeScript и фактической трассы. Неизвестный код остаётся обычным шагом кода; менять workflow здесь нельзя.</p>
    {(definition?.graphError || execution?.inspectionErrors?.graph || execution?.inspectionErrors?.state || execution?.inspectionErrors?.list) && onRetry && <button type="button" onClick={onRetry}>Повторить инспекцию</button>}
    {includeDeclared && (definition?.graphError ? <p role="alert">Не удалось загрузить граф: {definition.graphError}</p> : <StepOutline title="Объявленный поток" steps={declared} actual={false} />)}
    {execution?.inspectionLoading ? <p role="status">Загружаю инспекцию…</p>
      : execution?.inspectionErrors?.list ? <p role="alert">Не удалось загрузить запуск: {execution.inspectionErrors.list}</p>
      : <>
    {execution?.inspectionErrors?.graph
      ? <p role="alert">Не удалось загрузить трассу: {execution.inspectionErrors.graph}</p>
      : <StepOutline title="Трасса запуска" steps={execution?.steps ?? []} actual runStatus={execution?.status} />}
    {execution?.error && <div className="workflow-run-error" role="alert">{execution.error}</div>}
    <section className="workflow-state" aria-label="Состояние workflow только для чтения">
      <div className="workflow-step-heading"><h4>Durable state</h4><small>Текущее состояние workflow, секреты скрыты</small></div>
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
function ExecutionRow({ execution, selected, onSelect, cancelFact, onCancel }: { execution: WorkflowExecution; selected: boolean; onSelect: () => void; cancelFact?:CancelFact; onCancel?:()=>void }) {
  return <div><button type="button" className={`workflow-run-row ${selected ? "selected" : ""}`} aria-pressed={selected} onClick={onSelect}>
    <span className={`workflow-run-dot workflow-run-dot-${execution.status}`} aria-hidden="true" />
    <span><strong>{execution.workflowName}</strong><small>{execution.trigger} · {formatDate(execution.startedAt)}</small></span>
    <span><b>{statusLabel[execution.status]}</b><small>{duration(execution)}</small></span>
  </button>{onCancel && cancellableWorkflowRun(execution) && <button type="button" className="danger-button" aria-label={`Остановить запуск ${execution.workflowName} (${execution.id})`} disabled={cancelFact?.kind==="pending"||cancelFact?.kind==="accepted"} onClick={onCancel}>Остановить</button>}
    {cancelFact?.message && <p role="alert">{cancelFact.message}</p>}</div>;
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
  pendingStart?: PendingStart;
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
  onRun?: () => void;
  onToggleAutomation?: (automation: WorkflowAutomation) => void;
  onEnableAutomationSchedule?: (automation: WorkflowAutomation) => void;
  onSelectExecution?: (execution: WorkflowExecution) => void;
  cancelFacts?:ReadonlyMap<string,CancelFact>; onCancelExecution?:(execution:WorkflowExecution)=>void;
}

export function WorkflowWorkspace({
  overview,
  definition,
  initialSection = "definitions",
  selectedExecution,
  draftName,
  draftSource,
  creating = false,
  busy = false,
  operationError, writeRefreshWarning, pendingStart, onRetryStart,
  onSectionChange,
  onSelectDefinition,
  onReloadDefinition,
  onDraftNameChange,
  onDraftSourceChange,
  onCreate,
  onSave,
  onRetryInspection,
  onDelete,
  onRun,
  onToggleAutomation,
  onEnableAutomationSchedule,
  onSelectExecution, cancelFacts, onCancelExecution,
}: WorkflowWorkspaceProps) {
  const [localSection, setLocalSection] = React.useState<WorkflowSection>(initialSection);
  const [localExecution, setLocalExecution] = React.useState<WorkflowExecution | undefined>(selectedExecution ?? overview.activeRuns[0] ?? overview.executions[0]);
  React.useEffect(() => { if (selectedExecution) setLocalExecution(selectedExecution); }, [selectedExecution]);
  const section = localSection;
  const chooseSection = (next: WorkflowSection) => { setLocalSection(next); onSectionChange?.(next); };
  const chooseExecution = (execution: WorkflowExecution) => { setLocalExecution(execution); onSelectExecution?.(execution); };
  const inspectedExecution = localExecution ?? overview.activeRuns[0] ?? overview.executions[0];
  const source = draftSource ?? definition?.source ?? "";
  const name = draftName ?? definition?.name ?? "";
  const definitionRun = definition && inspectedExecution?.workflowName === definition.name ? inspectedExecution : undefined;
  const definitionsNotice = workflowBlockMessage(overview.listStatus, "definitions", overview.definitions.length > 0);
  const automationsNotice = workflowBlockMessage(overview.listStatus, "automations", overview.automations.length > 0);
  const runsNotice = workflowBlockMessage(overview.listStatus, "runs", overview.executions.length + overview.activeRuns.length > 0);
  const noticeRole = (block: WorkflowListBlock) => overview.listStatus?.[block] === "failed" ? "alert" : "status";

  return <div className={`workflow-page ${section === "definitions" ? "workflow-page-code" : ""}`}>
    <header className="workflow-hero" hidden={section === "definitions"}>
      <div><p>TypeScript — единственный редактор. Запуски, триггеры и трасса отделены от исходного кода.</p></div>
      <div className="workflow-summary" aria-label="Сводка рабочих процессов">
        <span><b>{overview.definitions.length}</b> определений</span>
        <span><b>{overview.automations.filter((item) => item.enabled).length}</b> автоматизаций включено</span>
        <span><b>{overview.activeRuns.length}</b> активных запусков</span>
      </div>
    </header>

    <nav className="workflow-tabs" aria-label="Разделы workflows">{(Object.keys(sectionLabels) as WorkflowSection[]).map((id) => <button type="button" aria-current={section === id ? "page" : "false"} key={id} onClick={() => chooseSection(id)}>{sectionLabels[id]}<span>{id === "definitions" ? overview.definitions.length : id === "automations" ? overview.automations.length : id === "executions" ? overview.executions.length : overview.activeRuns.length}</span></button>)}</nav>
    {operationError && <div className="workflow-operation-error" role="alert">{operationError}</div>}
    {writeRefreshWarning && <div className="workflow-operation-error" role="alert">{writeRefreshWarning}</div>}
    {pendingStart && <div className="workflow-operation-error" role={pendingStart.reason ? "alert" : "status"}>Запуск принят: {pendingStart.run_id} · {statusLabel[pendingStart.status]} (при принятии), {pendingStart.reason ? `сведения не загрузились: ${pendingStart.reason}` : "загружаю сведения…"}{pendingStart.reason && <button type="button" disabled={busy} onClick={onRetryStart}>Повторить чтение запуска</button>}</div>}

    {section === "definitions" && <div className="workflow-definition-layout">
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
      <section className="workflow-diagram workflow-inspection" aria-label="Схема workflow">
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
        <div className="workflow-editor-actions"><button type="button" className="primary-button" disabled={busy || (!definition && !creating) || !name.trim() || !source.trim()} onClick={onSave}>{busy ? "Сохраняю…" : "Сохранить"}</button><button type="button" className="quiet-button" disabled={busy || creating || !definition || !!pendingStart} onClick={onRun}>Запустить вручную</button><button type="button" className="danger-button" disabled={busy || creating || !definition} onClick={onDelete}>Удалить</button></div>
      </section>
      {definitionRun && <details className="workflow-run-extras"><summary>Трасса и состояние запуска</summary><WorkflowInspection execution={definitionRun} onRetry={onRetryInspection} includeDeclared={false} /></details>}
    </div>}

    {section === "automations" && <section className="workflow-section-panel" aria-label="Автоматизации триггеров">
      <div className="workflow-section-heading"><div><span className="eyebrow">TRIGGER AUTOMATIONS</span><h3>Автоматизации</h3></div><p>Триггеры объявляются в TypeScript. Здесь можно только включить или выключить сохранённую автоматизацию.</p></div>
      {automationsNotice ? <div className="workflow-empty" role={noticeRole("automations")}><span>{automationsNotice}</span></div> : overview.automations.length === 0 ? <div className="workflow-empty"><strong>Автоматизаций нет</strong><span>Они появятся после сохранения определения с триггером.</span></div> : <div className="workflow-automation-grid">{overview.automations.map((automation) => <article className={`workflow-automation ${automation.enabled ? "enabled" : "disabled"}`} key={automation.id}>
        <header><div><span>{automation.trigger.kind === "resource" ? "Ресурс" : automation.trigger.kind}</span><h4>{automation.trigger.kind === "resource" ? `Ресурс · ${automation.trigger.label}` : automation.trigger.label}</h4></div><button type="button" role="switch" aria-checked={automation.enabled} aria-label={`${automation.enabled ? "Выключить" : "Включить"} ${automation.workflowName}`} disabled={busy} onClick={() => onToggleAutomation?.(automation)}><span /></button></header>
        <p><strong>{automation.workflowName}</strong><span>{automation.enabled ? "Включена" : "Выключена"} · ревизия {automation.revision}</span></p>
        <ResourceTriggerFacts automation={automation} />
        {automation.diagnostic && <p role="alert">{automation.diagnostic}</p>}
        {automationUpdate(automation, "enableSchedule") && <button type="button" disabled={busy} onClick={() => onEnableAutomationSchedule?.(automation)}>Включить расписание</button>}
        <footer><span>Обновлено {formatDate(automation.updatedAt)}</span>{automation.nextRunAt && <span>Следующий запуск {formatDate(automation.nextRunAt)}</span>}</footer>
      </article>)}</div>}
    </section>}

    {section === "executions" && <div className="workflow-runs-layout">
      <section className="workflow-run-list" aria-label="История запусков"><div className="workflow-section-heading"><div><span className="eyebrow">EXECUTIONS / HISTORY</span><h3>История запусков</h3></div><p>Конкретные выполнения с фактической трассой, квитанциями и ошибками.</p></div>
        {runsNotice ? <div className="workflow-empty" role={noticeRole("runs")}><span>{runsNotice}</span></div> : overview.executions.length === 0 ? <div className="workflow-empty"><strong>История пуста</strong><span>Запустите определение вручную или включите триггер.</span></div> : overview.executions.map((execution) => <ExecutionRow execution={execution} selected={inspectedExecution?.id === execution.id} onSelect={() => chooseExecution(execution)} cancelFact={cancelFacts?.get(execution.id)} onCancel={onCancelExecution && (()=>onCancelExecution(execution))} key={execution.id} />)}
      </section><WorkflowInspection definition={definition?.name === inspectedExecution?.workflowName ? definition : undefined} execution={inspectedExecution} onRetry={onRetryInspection} />
    </div>}

    {section === "active" && Array.from(cancelFacts?.values() ?? []).map(fact => fact.kind === "accepted" && fact.message && !ACTIVE_RUN.includes(fact.receipt.status) &&
      <p className="workflow-operation-error" key={fact.receipt.id} role={fact.message ? "alert" : "status"}>Запуск «{fact.receipt.workflowName}» ({fact.receipt.id}): {statusLabel[fact.receipt.status]}{fact.message && `. ${fact.message}`}</p>)}
    {section === "active" && <div className="workflow-runs-layout">
      <section className="workflow-run-list" aria-label="Активные запуски"><div className="workflow-section-heading"><div><span className="eyebrow">ACTIVE RUNS</span><h3>Активные запуски</h3></div><p>Сейчас выполняются или ждут внешнего события.</p></div>
        {runsNotice ? <div className="workflow-empty" role={noticeRole("runs")}><span>{runsNotice}</span></div> : overview.activeRuns.length === 0 ? <div className="workflow-empty"><strong>Активных запусков нет</strong><span>Завершённые запуски остаются в истории.</span></div> : overview.activeRuns.map((execution) => <ExecutionRow execution={execution} selected={inspectedExecution?.id === execution.id} onSelect={() => chooseExecution(execution)} cancelFact={cancelFacts?.get(execution.id)} onCancel={onCancelExecution && (()=>onCancelExecution(execution))} key={execution.id} />)}
      </section><WorkflowInspection definition={definition?.name === inspectedExecution?.workflowName ? definition : undefined} execution={inspectedExecution} onRetry={onRetryInspection} />
    </div>}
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
    let definitionsHandled = false;
    const openFirstDefinition = (partial: WorkflowOverview) => {
      if (request !== loadRequest.current || definitionsHandled || (partial.listStatus?.definitions ?? "ready") !== "ready") return;
      definitionsHandled = true;
      const selectedName = definition?.name && partial.definitions.some((item) => item.name === definition.name) ? definition.name : partial.definitions[0]?.name;
      if (selectedName) {
        void openDefinition(selectedName).catch((cause) => { setDefinition(undefined); setOperationError(cause instanceof Error ? cause.message : "Не удалось открыть workflow"); });
      } else { setDefinition(undefined); setDraftName(""); setDraftSource(""); }
    };
    try {
      const {next,publish} = await readOverview(undefined, (partial) => {
        if (request !== loadRequest.current) return;
        setOverview(current => mergeWorkflowOverview(current, partial));
        openFirstDefinition(partial);
      }, true);
      if (request !== loadRequest.current) return;
      publish();
      openFirstDefinition(next);
      setSelectedExecution((current) => [...next.activeRuns, ...next.executions].find((run) => run.id === current?.id) ?? next.activeRuns[0] ?? next.executions[0]);
    } catch (cause) { setError(cause instanceof Error ? cause.message : "Не удалось загрузить workflows"); }
  }, [client, definition?.name, openDefinition]);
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
    if (!definition || !window.confirm(`Удалить workflow «${definition.name}»?`)) return;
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
  const run = () => {
    if (!definition || acceptedStarts.has(definition.name)) return;
    const name = definition.name, attempt = runAttempt.current?.name === name ? runAttempt.current : { name, key: crypto.randomUUID() };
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
    const name = definition?.name, receipt = name ? acceptedStarts.get(name) : undefined;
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
    return !dirty || window.confirm("В коде workflow есть несохранённые изменения. Отбросить их?");
  };

  if (error) return <div className="workflow-page-state workflow-page-error" role="alert"><strong>Не удалось открыть рабочие процессы</strong><span>{error}</span><button type="button" className="quiet-button" onClick={() => void load()}>Повторить</button></div>;
  return <WorkflowWorkspace overview={projectedCancelOverview(overview,cancelFacts)} definition={definition} selectedExecution={selectedExecution && projectWorkflowCancel(selectedExecution,cancelFacts)} cancelFacts={cancelFacts} onCancelExecution={execution=>void cancelExecution(execution)} draftName={draftName} draftSource={draftSource} creating={creating} busy={busy} operationError={operationError} writeRefreshWarning={writeRefreshWarning} pendingStart={definition && acceptedStarts.get(definition.name)} onRetryStart={retryStart}
    onSelectDefinition={(name) => {
      if (!name || name === definition?.name || !canLeaveDraft()) return;
      void operate(() => openDefinition(name));
    }}
    onReloadDefinition={() => { if (definition) void operate(() => openDefinition(definition.name, true)); }}
    onDraftNameChange={setDraftName} onDraftSourceChange={setDraftSource}
    onCreate={() => { if (!canLeaveDraft()) return; selectionVersion.current += 1; setCreating(true); setDefinition(undefined); setDraftName(""); setDraftSource(NEW_WORKFLOW_SOURCE); setOperationError(""); }}
    onSave={() => void save()} onRetryInspection={retryInspection} onDelete={remove} onRun={run}
    onToggleAutomation={(automation) => changeAutomation(automation, "toggle")}
    onEnableAutomationSchedule={(automation) => changeAutomation(automation, "enableSchedule")}
    onSelectExecution={(execution) => void inspectExecution(execution)} />;
}
