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
const knownScheduleRefusal = (status: number | undefined, detail: string) => status === 409 && ["schedule_changed", "schedule_not_cancellable"].includes(detail);
export function scheduledCancellationMessage(task: ScheduledIdentity, status: number | undefined, detail: string): string {
  return knownScheduleRefusal(status,detail) ? `Отмена расписания ${task.id} отклонена: ${detail}` : `Отмена расписания ${task.id} не подтверждена. Исход неизвестен. ${detail}`;
}

export function ScheduledTasksPanel() {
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
      if (!response.ok) throw new Error((body && "error" in body && body.error) || "Не удалось прочитать расписания.");
      if (request !== readSequence.current) return;
      if (!isScheduledTasksResponse(body)) throw new Error("Не удалось прочитать расписания: некорректный ответ.");
      const rows = body.tasks;
      setTasks(rows);
      setCancelErrors(current => { const next = new Map(current); for (const task of rows) if (scheduledTerminal(task)) next.delete(scheduleKey(task)); return next; });
      setErrors(body.errors);
      setError(undefined);
    } catch (cause) {
      if (request === readSequence.current) setError((cause instanceof Error ? cause.message : String(cause)) || "Не удалось прочитать расписания.");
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
      return new Map(current).set(key, scheduledCancellationMessage(task,status,detail));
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

  return <section className="scheduled-tasks-panel" aria-labelledby="scheduled-tasks-title">
    <div className="scheduled-tasks-heading">
      <div><h3 id="scheduled-tasks-title">По расписанию</h3><p>Одноразовые действия с заданным временем запуска.</p></div>
      <button className="quiet-button" disabled={loading} onClick={() => void load()} aria-label="Обновить расписание">{loading ? "Читаю…" : "Обновить"}</button>
    </div>
    {error && <div className="scheduled-tasks-error" role="alert">{error}</div>}
    {visibleScheduledCancelWarnings(tasks,cancelErrors).map(warning => <div className="scheduled-tasks-warning" role="alert" key={warning}>{warning}</div>)}
    {errors?.map((item) => <div className="scheduled-tasks-warning" key={item.source}>Источник {item.source} недоступен: {item.error}</div>)}
    {loading && tasks.length === 0 && <div className="scheduled-tasks-empty">Загружаю расписание…</div>}
    {!loading && !error && tasks.length === 0 && !errors.length && <div className="scheduled-tasks-empty">Запланированных задач нет.</div>}
    <div className="scheduled-tasks-list">
      {tasks.map((task) => {
        const key = scheduleKey(task);
        const due = task.dueAt ? formatTime(task.dueAt) : "после завершения зависимостей";
        return <article className={"scheduled-task-card" + (task.overdue ? " scheduled-task-overdue" : "")} key={key}>
          <div className="scheduled-task-head">
            <div><span className={"job-state job-state-" + task.state}>{task.overdue ? "просрочено · " : ""}{stateLabels[task.state] || task.state}</span><strong>Одноразовое продолжение</strong></div>
            <span className="scheduled-task-harness">{task.harness}</span>
          </div>
          <p className="scheduled-task-message">{task.message}</p>
          <dl className="scheduled-task-facts">
            <div><dt>Следующее время</dt><dd className={task.overdue ? "scheduled-task-due-overdue" : ""}>{due}</dd></div>
            <div><dt>Проект</dt><dd title={task.project || undefined}>{task.project || "не определён"}</dd></div>
            <div><dt>Сессия</dt><dd title={task.sessionId}>{task.sessionTitle || task.sessionId}</dd></div>
            <div><dt>Создано</dt><dd>{formatTime(task.createdAt)}</dd></div>
            {task.lastWakeAt && <div><dt>Последний wake</dt><dd>{formatTime(task.lastWakeAt)}</dd></div>}
            {task.reason && <div><dt>Причина</dt><dd>{task.reason}</dd></div>}
          </dl>
          <div className="scheduled-task-meta"><code>{task.id}</code>{task.requestId && <span>ключ · <code>{task.requestId}</code></span>}{task.sequence !== null && <span>выполнений · {task.sequence}</span>}</div>
          {task.actions.length > 0 && <div className="scheduled-task-actions">{task.actions.map((action) => <button key={action} className={"danger-button"} disabled={saving !== undefined} onClick={() => void control(task, action)}>{saving === key ? "Сохраняю…" : "Отменить"}</button>)}</div>}
        </article>;
      })}
    </div>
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
const jobStateLabel = (state: HerderJobState) => ({
  queued: "В очереди",
  running: "Выполняется",
  waiting: "Ожидание",
  cancelling: "Отмена",
  completed: "Завершена",
  failed: "Ошибка",
  cancelled: "Отменена",
  interrupted: "Прервана",
}[state] ?? state);

export function backgroundJobSummary(jobs: readonly Pick<HerderJob, "state">[]) {
  return {
    active: jobs.filter(job => job.state === "queued" || job.state === "running" || job.state === "waiting" || job.state === "cancelling").length,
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
  const {active, failed} = backgroundJobSummary(jobs);
  return <div className="jobs-scroll"><div className="jobs-page">
    <ScheduledTasksPanel />
    <section className="background-jobs-panel" aria-labelledby="background-jobs-title">
    <div className="jobs-hero">
      <div><h3 id="background-jobs-title">В фоне</h3><p>Операции BezHarness: текущее состояние, история и результат.</p></div>
      <div className="jobs-summary"><span><b>{active}</b> активных</span><span><b>{jobs.length}</b> в истории</span>{failed > 0 && <span className="jobs-failed-count"><b>{failed}</b> с ошибками</span>}<button className="quiet-button" disabled={loading} onClick={onRefresh} aria-label="Обновить фоновые операции">{loading ? "Обновляю…" : "Обновить"}</button></div>
    </div>
    {error && <div className="statistics-warning">Не удалось обновить задачи: {error}</div>}
    {cancelWarnings.map(warning => <div className="statistics-warning" key={warning}>{warning}</div>)}
    {loading && jobs.length === 0 && <div className="statistics-loading"><div className="session-loading-orbit"><span /><span /><span /></div><strong>Загружаю задачи…</strong></div>}
    {!loading && jobs.length === 0 && <div className="jobs-empty">Задач пока нет. Здесь появятся фоновые экспорты, конвертации, браузерная работа и сверка.</div>}
    <div className="jobs-list">{jobs.map((job) => {
      const cancellable = job.state === "queued" || job.state === "running" || job.state === "waiting";
      const progress = Math.max(0, Math.min(1, job.progress ?? (job.state === "completed" ? 1 : 0)));
      return <article className={`job-card job-${job.state}`} key={job.id}>
        <div className="job-head"><div><span className={`job-state job-state-${job.state}`}>{jobStateLabel(job.state)}</span><strong>{job.kind}</strong></div><time title={new Date(job.updatedAt).toLocaleString()}>{formatSessionAge(job.updatedAt, Date.now())}</time></div>
        <div className="job-progress"><span style={{ width: `${progress * 100}%` }} /></div>
        <div className="job-meta"><code>{job.id}</code>{job.ownerSessionId && <span>владелец · <code>{job.ownerSessionId}</code></span>}<span>обновлено · {new Date(job.updatedAt).toLocaleString()}</span></div>
        {job.statusMessage && <p className="job-status-message">{job.statusMessage}</p>}
        {job.error && <div className="job-error">{job.error}</div>}
        {job.result !== undefined && <details className="job-result"><summary>Результат</summary><pre>{JSON.stringify(job.result, null, 2)}</pre></details>}
        <div className="job-actions"><code>{job.resultRef}</code>{cancellable && <button className="danger-button" disabled={cancellingJobIds.has(job.id)} onClick={() => onCancel(job.id)}>{cancellingJobIds.has(job.id) ? "Отменяю…" : "Отмена"}</button>}</div>
      </article>;
    })}</div>
    </section>
  </div></div>;
}
