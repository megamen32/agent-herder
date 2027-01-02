import * as React from "react";

type ScheduledTaskAction = "cancel";
type ScheduledTask = {
  id: string;
  kind: "resume-after";
  state: string;
  harness: string;
  sessionId: string;
  sessionTitle: string | null;
  project: string | null;
  requestId: string | null;
  message: string;
  createdAt: string | null;
  dueAt: string | null;
  lastWakeAt: string | null;
  sequence: number | null;
  reason: string | null;
  overdue: boolean;
  actions: ScheduledTaskAction[];
};
type ScheduledTasksResponse = {
  tasks: ScheduledTask[];
  errors: Array<{ source: string; error: string }>;
};
const scheduledTerminalStates = ["resumed", "cancelled", "complete", "confirmed", "rejected", "failed"];

export function isScheduledTasksResponse(value: unknown): value is ScheduledTasksResponse {
  const result = value as Partial<ScheduledTasksResponse> | null | undefined;
  return Array.isArray(result?.tasks) && Array.isArray(result?.errors);
}

const stateLabels: Record<string, string> = {
  scheduled: "запланировано",
  waiting: "ждёт срока или зависимостей",
  dispatching: "передаётся",
  delivery_unknown: "исход неизвестен",
  blocked: "заблокировано",
  complete: "выключено",
  resumed: "выполнено",
  cancelled: "отменено",
  confirmed: "подтверждено",
  rejected: "отклонено",
  failed: "не удалось выполнить",
  delivery_failed: "ошибка доставки",
  delivery_blocked: "доставка заблокирована",
};

function formatTime(value: string | null): string {
  if (!value) return "не задано";
  const at = Date.parse(value);
  if (!Number.isFinite(at)) return "время не подтверждено";
  return new Intl.DateTimeFormat("ru-RU", { dateStyle: "medium", timeStyle: "short" }).format(at);
}


type ScheduledIdentity = {kind:string;id:string};
export const scheduleKey = (task: ScheduledIdentity): string => JSON.stringify([task.kind, task.id]);
export function isScheduledCancelReceipt(expected: ScheduledIdentity, body: unknown): boolean {
  const task = (body as {task?: Partial<ScheduledTask>} | undefined)?.task;
  return task?.kind === expected.kind && task.id === expected.id && task.state === "cancelled" && Array.isArray(task.actions) && task.actions.length === 0;
}
const scheduledTerminal = (task: {state:string}) => ["cancelled", "confirmed", "rejected", "failed"].includes(task.state);
export function visibleScheduledCancelWarnings(tasks: readonly (ScheduledIdentity & {state:string})[], warnings: ReadonlyMap<string,string>): string[] {
  const terminal = new Set(tasks.filter(scheduledTerminal).map(scheduleKey));
  return [...warnings].filter(([key]) => !terminal.has(key)).map(([, warning]) => warning);
}
export function scheduledTaskName(task: Pick<ScheduledTask, "sessionTitle" | "message">): string {
  return task.sessionTitle?.trim() || task.message.trim() || "Продолжить задачу";
}
type WorkItem = readonly [list: string, item: string];
/** `ui-chats: you do this one item of the shared list "agent-herder"` → ["agent-herder", "ui-chats"]. */
export function promptItem(prompt: unknown): [string, string] | undefined {
  const match = typeof prompt === "string" ? /^([\w.-]+): you do this one item of the shared list "([^"]+)"/.exec(prompt) : null;
  return match ? [match[2], match[1]] : undefined;
}
/** Items of the shared lists in words: "ui chats (agent-herder)", items of one list joined. */
export function workSubject(items: readonly WorkItem[]): string {
  const lists = new Map<string, string[]>();
  for (const [list, item] of items) { const names = lists.get(list) ?? []; if (!names.includes(item)) names.push(item); lists.set(list, names); }
  const words = (item: string) => item.replace(/[-_]+/g, " ");
  return [...lists].flatMap(([list, names]) => lists.size === 1 ? [`${names.map(words).join(", ")} (${list})`] : names.map(name => `${words(name)} (${list})`)).join(", ");
}
const STEP_WORDS: Record<string, string> = { "autopilot.tick": "Шаг автопилота", "agent.ask": "Вопрос агенту", sleep: "Пауза перед следующим шагом" };
const RESULT_SHAPES: ReadonlyArray<readonly [string[], string]> = [[["chats", "sweep"], "Поиск задач для автопилота"], [["open", "told", "waiting"], "Слияние проверенных изменений"], [["repos", "red"], "Исправление ошибок сборки"]];
const isWorkItem = (value: unknown): value is WorkItem => Array.isArray(value) && value.length === 2 && value.every(part => typeof part === "string");
type JobNaming = Pick<HerderJob, "kind" | "statusMessage"> & Partial<Pick<HerderJob, "result" | "ownerSessionId">>;
export const jobTaskName = (task: JobNaming): string => { const { title, subject } = jobTaskParts(task); return subject ? `${title} · ${subject}` : title; };
/** What a background job is, from whatever its answer holds: description, hand-out items, step, answer shape, chat, kind. */
export function jobTaskParts(task: JobNaming): { title: string; subject: string } {
  const named = (title: string, subject = "") => ({ title, subject });
  const description = task.statusMessage?.trim();
  if (description && !/^workflow\s+(completed|suspended|failed|waiting|running)$/iu.test(description)) return named(description);
  const result = (task.result && typeof task.result === "object" ? task.result : {}) as Record<string, unknown>;
  const items = Object.values((result.dispatch ?? {}) as Record<string, { hand_out_item?: unknown } | null>).map(step => step?.hand_out_item).filter(isWorkItem);
  if (items.length) return named("Раздача задач агентам", workSubject(items));
  const step = Array.isArray(result.pending) ? result.pending.map(item => STEP_WORDS[(item as { kind?: string } | null)?.kind ?? ""]).find(Boolean) : undefined;
  if (step) return named(step);
  const shape = RESULT_SHAPES.find(([keys]) => keys.every(key => key in result));
  if (shape) return named(shape[1]);
  if (task.ownerSessionId) return named("Работа для чата");
  return named(task.kind === "workflow" ? "Процесс без описания" : task.kind.replaceAll(/[._-]+/g, " ").replace(/^./, (letter) => letter.toLocaleUpperCase("ru-RU")));
}
export function visibleCompletedJobs<T extends {state: string; updatedAt: string}>(jobs: readonly T[], all = false): T[] {
  return jobs.filter((job) => ["completed", "failed", "cancelled", "interrupted"].includes(job.state))
    .sort((a, b) => Date.parse(b.updatedAt) - Date.parse(a.updatedAt)).slice(0, all ? undefined : 10);
}
export function visibleScheduledHistory<T extends {state: string; createdAt: string | null; lastWakeAt: string | null}>(tasks: readonly T[], all = false): T[] {
  return tasks.filter((task) => scheduledTerminalStates.includes(task.state))
    .sort((a, b) => Date.parse(b.lastWakeAt || b.createdAt || "") - Date.parse(a.lastWakeAt || a.createdAt || "")).slice(0, all ? undefined : 10);
}
function History<T>({items, render}: {items: T[]; render: (item: T) => React.ReactNode}) {
  const [all, showAll] = React.useState(false);
  return items.length ? <details className="scheduled-history"><summary>Выполнено · {items.length}</summary>
    <ul className="rows">{items.slice(0, all ? undefined : 10).map(render)}</ul>
    {items.length > 10 && <button className="btn" onClick={() => showAll(!all)}>{all ? "Только последние 10" : "Показать все"}</button>}
  </details> : null;
}
const knownScheduleRefusal = (status: number | undefined, detail: string) => status === 409 && ["schedule_changed", "schedule_not_cancellable"].includes(detail);
export function scheduledCancellationMessage(task: ScheduledIdentity, status: number | undefined, detail: string): string {
  void task;
  return knownScheduleRefusal(status,detail) ? "Задача уже изменилась или не может быть отменена." : "Не удалось подтвердить остановку. Обновите список и проверьте состояние.";
}

export function ScheduledTasksPanel({ onRefresh, refreshing = false }: { onRefresh?: () => void; refreshing?: boolean } = {}) {
  const [tasks, setTasks] = React.useState<ScheduledTask[]>([]);
  const [errors, setErrors] = React.useState<ScheduledTasksResponse["errors"]>([]);
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string>();
  const [saving, setSaving] = React.useState<string>();
  const [cancelErrors, setCancelErrors] = React.useState<ReadonlyMap<string,string>>(() => new Map());
  const cancelGate = React.useRef(false), readSequence = React.useRef(0);

  const load = React.useCallback(async () => {
    const request = ++readSequence.current; setLoading(true);
    try {
      const response = await fetch("/api/scheduled-tasks", { cache: "no-store", signal: AbortSignal.timeout(15_000) });
      const body = await response.json().catch(() => undefined) as ScheduledTasksResponse | { error?: string } | undefined;
      if (!response.ok) throw new Error("Не удалось прочитать расписание.");
      if (request !== readSequence.current) return;
      if (!isScheduledTasksResponse(body)) throw new Error("Не удалось прочитать расписания: некорректный ответ.");
      const rows = body.tasks;
      setTasks(rows);
      setCancelErrors(current => { const next = new Map(current); for (const task of rows) if (scheduledTerminal(task)) next.delete(scheduleKey(task)); return next; });
      setErrors(body.errors);
      setError(undefined);
    } catch (cause) {
      if (request === readSequence.current) setError("Расписание сейчас недоступно. Попробуйте обновить список.");
    } finally {
      if (request === readSequence.current) setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 15_000);
    return () => window.clearInterval(timer);
  }, [load]);

  const control = async (task: ScheduledTask, action: ScheduledTaskAction) => {
    if (cancelGate.current) return;
    cancelGate.current = true;
    const key = scheduleKey(task); setSaving(key);
    const rememberFailure = (status: number | undefined, detail: string) => setCancelErrors(current => {
      // A documented refusal now cannot resolve uncertainty from an earlier attempt.
      if (knownScheduleRefusal(status,detail) && current.has(key)) return current;
      return new Map(current).set(key, `${scheduledTaskName(task)}: ${scheduledCancellationMessage(task,status,detail)}`);
    });
    try {
      const response = await fetch("/api/scheduled-tasks/" + task.kind + "/" + encodeURIComponent(task.id), {
        method: "POST",
        headers: { "content-type": "application/json" },
        signal: AbortSignal.timeout(15_000),
        body: JSON.stringify({ action }),
      });
      const body = await response.json().catch(() => undefined) as { error?: string } | undefined;
      if (!response.ok) { rememberFailure(response.status, typeof body?.error === "string" ? body.error : "Действие над расписанием не подтверждено."); return; }
      if (isScheduledCancelReceipt(task,body)) {
        ++readSequence.current;
        setTasks(current => current.map(row => scheduleKey(row) === key ? {...row,state:"cancelled",actions:[],overdue:false} : row));
        setCancelErrors(current => { const next = new Map(current); next.delete(key); return next; });
      } else rememberFailure(undefined,"Квитанция отмены расписания не подтверждена.");
      await load();
    } catch (cause) {
      rememberFailure(undefined,cause instanceof Error ? cause.message : String(cause));
    } finally {
      cancelGate.current = false; setSaving(undefined);
    }
  };

  const pending = tasks.filter((task) => !scheduledTerminalStates.includes(task.state));
  const history = visibleScheduledHistory(tasks, true);
  return <section className="scheduled-tasks-panel card" aria-labelledby="scheduled-tasks-title">
    <div className="jobs-card-head">
      <h3 id="scheduled-tasks-title" className="section-title">Запустится само</h3>
      <button className="btn" disabled={loading || refreshing} onClick={() => { void load(); onRefresh?.(); }} aria-label="Обновить расписание и задачи">{loading || refreshing ? "Обновляю…" : "Обновить"}</button>
    </div>
    {error && <div className="notice wait scheduled-tasks-error" role="alert">{error}</div>}
    {visibleScheduledCancelWarnings(tasks,cancelErrors).map(warning => <div className="notice wait scheduled-tasks-warning" role="alert" key={warning}>{warning}</div>)}
    {!error && errors.length > 0 && <div className="notice wait">Не удалось получить часть расписания. Попробуйте обновить список.</div>}
    {loading && tasks.length === 0 && <p className="row-sub">Загружаю расписание…</p>}
    {!loading && !error && !errors.length && pending.length === 0 && <p className="row-sub">Нет задач, которые запустятся сами.</p>}
    {pending.length > 0 && <ul className="rows scheduled-tasks-list">
      {pending.map((task) => {
        const key = scheduleKey(task);
        const due = task.dueAt ? formatTime(task.dueAt) : "после завершения зависимостей";
        return <li className="scheduled-task-card" key={key}>
          <div className="row-top"><strong>{scheduledTaskName(task)}</strong>
            {task.actions.length > 0 && <span className="scheduled-task-actions">{task.actions.map((action) => <button key={action} className="btn danger stop" disabled={saving !== undefined} onClick={() => void control(task, action)}>{saving === key ? "Сохраняю…" : "Отменить"}</button>)}</span>}</div>
          <span className="row-sub"><span className="state wait">{task.overdue ? "Пора запускать" : stateLabels[task.state] || "Ожидает запуска"}</span> · следующий запуск {due}</span>
          <details className="settings-advanced"><summary>Подробности</summary>{task.sessionTitle?.trim() && task.message.trim() && <p>{task.message}</p>}<p>{task.harness}{task.project ? ` · ${task.project}` : ""}</p>{task.reason && <p>{task.reason}</p>}<small>{formatTime(task.createdAt)}{task.lastWakeAt ? ` · последний запуск ${formatTime(task.lastWakeAt)}` : ""}</small><code>{task.id}</code></details>
        </li>;
      })}
    </ul>}
    <History items={history} render={task => <li className="scheduled-task-card" key={scheduleKey(task)}>
      <div className="row-top"><strong>{scheduledTaskName(task)}</strong><span className="state">{stateLabels[task.state]}</span></div>
      <span className="row-sub">{formatTime(task.lastWakeAt || task.createdAt)}</span>
      <details className="settings-advanced"><summary>Подробности</summary>{task.sessionTitle?.trim() && task.message.trim() && <p>{task.message}</p>}{task.reason && <p>{task.reason}</p>}<code>{task.id}</code></details>
    </li>} />
  </section>;
}

type HerderJobState = "queued" | "running" | "waiting" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
export type HerderJob = { id: string; kind: string; state: HerderJobState; createdAt: string; updatedAt: string; ownerSessionId?: string; progress?: number; statusMessage?: string; result?: unknown; error?: string; resultRef: string };
const formatSessionAge = (value: string, now: number) => {
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) return "";
  const ageMs = Math.max(0, now - timestamp);
  const minute = 60_000;
  const hour = 60 * minute;
  const day = 24 * hour;
  if (ageMs < minute) return "только что";
  if (ageMs < hour) return `${Math.floor(ageMs / minute)} мин`;
  if (ageMs < day) return `${Math.floor(ageMs / hour)} ч`;
  if (ageMs < 2 * day) return "вчера";
  if (ageMs < 31 * day) return `${Math.floor(ageMs / day)} дн`;
  return `${Math.max(1, Math.floor(ageMs / (30 * day)))} мес`;
};
const JOB_STATES: Record<HerderJobState, readonly [tone: "" | "ok" | "wait" | "bad", word: string]> = {
  queued: ["wait", "В очереди"], running: ["ok", "Идёт"], waiting: ["wait", "Ждёт"], cancelling: ["wait", "Останавливается"],
  completed: ["", "Завершена"], failed: ["bad", "Ошибка"], cancelled: ["", "Отменена"], interrupted: ["bad", "Прервана"],
};
/** The state of a job as a coloured word for its muted line. */
export function jobLine(state: HerderJobState): { tone: string; word: string } {
  const [tone, word] = JOB_STATES[state] ?? ["", state];
  return { tone, word };
}

const isActiveJob = ({state}: Pick<HerderJob, "state">) =>
  state === "queued" || state === "running" || state === "waiting" || state === "cancelling";

export function backgroundJobSummary(jobs: readonly Pick<HerderJob, "state">[]) {
  return {
    active: jobs.filter(isActiveJob).length,
    failed: jobs.filter(job => job.state === "failed" || job.state === "interrupted").length,
  };
}

export function visibleCancelWarnings(jobs: readonly Pick<HerderJob, "id" | "state">[], warnings: ReadonlyMap<string, string>): string[] {
  const terminal = new Set(jobs.filter(job => ["completed", "failed", "cancelled", "interrupted"].includes(job.state)).map(job => job.id));
  return [...warnings].filter(([id]) => !terminal.has(id)).map(([, warning]) => warning);
}

type JobsApi = <T>(path: string, init?: RequestInit) => Promise<T>;

/** The background operation list remains independent of the selected session and outbox receipts. */
export function useJobs(api: JobsApi) {
  const [jobs, setJobs] = React.useState<HerderJob[]>([]);
  const [jobsLoading, setJobsLoading] = React.useState(false);
  const [jobsReadError, setJobsReadError] = React.useState<string>();
  const [cancelErrors, setCancelErrors] = React.useState<ReadonlyMap<string, string>>(() => new Map());
  const [cancellingJobIds, setCancellingJobIds] = React.useState<ReadonlySet<string>>(() => new Set());
  const pendingCancels = React.useRef(new Set<string>()), request = React.useRef(0);
  const loadJobs = React.useCallback(async () => {
    const id = ++request.current;
    setJobsLoading(true);
    try {
      const result = await api<{ jobs: HerderJob[] }>("/api/jobs?limit=100");
      if (request.current !== id) return;
      setJobs(result.jobs);
      setJobsReadError(undefined);
    } catch (error) {
      if (request.current === id) setJobsReadError(error instanceof Error ? error.message : String(error));
    } finally {
      if (request.current === id) setJobsLoading(false);
    }
  }, [api]);
  React.useEffect(() => {
    void loadJobs();
    const timer = window.setInterval(() => void loadJobs(), 30_000);
    return () => { window.clearInterval(timer); request.current++; };
  }, [loadJobs]);
  const cancelJob = async (jobId: string) => {
    if (pendingCancels.current.has(jobId)) return;
    pendingCancels.current.add(jobId);
    setCancellingJobIds(new Set(pendingCancels.current));
    try {
      try {
        await api(`/api/jobs/${encodeURIComponent(jobId)}/cancel`, { method: "POST", body: JSON.stringify({}) });
        setCancelErrors(current => {
          if (!current.has(jobId)) return current;
          const next = new Map(current); next.delete(jobId); return next;
        });
      } catch (error) {
        const detail = error instanceof Error ? error.message : String(error);
        setCancelErrors(current => new Map(current).set(jobId, `Отмена задачи ${jobId} не подтверждена. Исход неизвестен. ${detail}`));
      }
      await loadJobs();
    } finally { pendingCancels.current.delete(jobId); setCancellingJobIds(new Set(pendingCancels.current)); }
  };
  return {jobs, jobsLoading, jobsError: jobsReadError, cancelWarnings: visibleCancelWarnings(jobs, cancelErrors), cancellingJobIds, loadJobs, cancelJob, activeJobsCount: backgroundJobSummary(jobs).active};
}

export function JobsView({ jobs, loading, error, cancelWarnings = [], cancellingJobIds, onRefresh, onCancel }: {
  jobs: HerderJob[]; loading: boolean; error?: string; cancelWarnings?: readonly string[]; cancellingJobIds: ReadonlySet<string>; onRefresh: () => void; onCancel: (jobId: string) => void;
}) {
  const activeJobs = jobs.filter(isActiveJob);
  const completedJobs = visibleCompletedJobs<HerderJob>(jobs, true);
  const renderJob = (job: HerderJob) => <JobRow key={job.id} job={job} cancelling={cancellingJobIds.has(job.id)} onCancel={onCancel} />;
  return <div className="jobs-scroll"><div className="jobs-page">
    <ScheduledTasksPanel onRefresh={onRefresh} refreshing={loading} />
    <section className="background-jobs-panel card" aria-labelledby="background-jobs-title">
    <h3 id="background-jobs-title" className="section-title">Идёт сейчас</h3>
    {error && <div className="notice wait statistics-warning">Не удалось обновить задачи: {error}</div>}
    {cancelWarnings.map(warning => <div className="notice wait statistics-warning" key={warning}>{warning}</div>)}
    {loading && jobs.length === 0 && <p className="row-sub">Загружаю задачи…</p>}
    {!loading && !activeJobs.length && <p className="row-sub">Сейчас ничего не выполняется.</p>}
    {activeJobs.length > 0 && <ul className="jobs-list rows">{activeJobs.map(renderJob)}</ul>}
    <History items={completedJobs} render={renderJob} />
    </section>
  </div></div>;
}

/** One row: name and a muted state line; a press opens the result, the stop button stays on the right. */
function JobRow({ job, cancelling, onCancel }: { job: HerderJob; cancelling: boolean; onCancel: (jobId: string) => void }) {
  const [open, setOpen] = React.useState(false);
  const cancellable = job.state === "queued" || job.state === "running" || job.state === "waiting";
  const { tone, word } = jobLine(job.state), { title, subject } = jobTaskParts(job);
  return <li className={`job-card job-${job.state}`}>
    <div className="job-line">
      <button type="button" className="job-open" aria-expanded={open} onClick={() => setOpen(!open)}>
        <strong>{title}{subject && <span className="job-subject"><span className="job-sep"> · </span>{subject}</span>}</strong>
        <span className="row-sub"><span className={`state ${tone}`}>{word}</span> <time>{formatSessionAge(job.updatedAt, Date.now())}</time></span>
      </button>
      {cancellable && <button type="button" className="btn danger stop" disabled={cancelling} onClick={() => onCancel(job.id)}>{cancelling ? "Останавливаю…" : "Остановить"}</button>}
    </div>
    {open && <div className="job-more">
      {job.error && <p className="notice bad">{job.error}</p>}
      {job.result !== undefined ? <pre className="job-result">{JSON.stringify(job.result, null, 2)}</pre> : <p className="row-sub">Результата пока нет.</p>}
      <code className="row-sub">{job.id}</code>
    </div>}
  </li>;
}
