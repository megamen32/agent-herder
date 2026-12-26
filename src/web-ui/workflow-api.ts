import { sessionUrl } from "./session-list.js";
export type WorkflowRunStatus = "queued" | "running" | "waiting" | "cancelling" | "completed" | "failed" | "cancelled" | "interrupted";
export type WorkflowStepStatus = "pending" | "running" | "waiting" | "completed" | "failed" | "skipped" | "unknown"; export type WorkflowStepKind = "trigger" | "phase" | "agent" | "branch" | "wait" | "retry" | "receipt" | "code";
export interface WorkflowDefinitionSummary {
  name: string;
  revision: number;
  updatedAt: string;
}

export interface WorkflowDefinition extends WorkflowDefinitionSummary {
  source: string;
  graph?: WorkflowStep[];
  graphError?: string;
  graphRevisionConflict?: boolean;
}
export type WorkflowResourceTriggerMode = "push" | "polling"; export type WorkflowResourceTriggerStatus = "push" | "polling" | "offline" | "unsupported" | "unauthorized";
export type WorkflowResourceSubscriptionState = "subscribed" | "polling" | "offline" | "unsupported" | "unauthorized";

/** Presentation contract only. Subscription transport stays owned by the backend integration. */
export interface WorkflowResourceTriggerState {
  mode?: WorkflowResourceTriggerMode;
  status?: WorkflowResourceTriggerStatus;
  armedWaits?: number;
  subscriptionState?: WorkflowResourceSubscriptionState;
  target?: string;
  uri?: string;
  linkedRun?: { id: string; status: WorkflowRunStatus };
}

export type WorkflowTrigger = {
  kind: "cron" | "event" | "webhook";
  label: string;
} | {
  kind: "resource";
  label: string;
  resource: WorkflowResourceTriggerState;
};

export interface WorkflowAutomation {
  id: string;
  workflowName: string;
  enabled: boolean;
  revision: number;
  trigger: WorkflowTrigger;
  updatedAt: string;
  nextRunAt?: string;
  diagnostic?: string;
}

export interface WorkflowStep {
  id: string;
  kind: WorkflowStepKind;
  label: string;
  status: WorkflowStepStatus;
  startedAt?: string;
  finishedAt?: string;
  retries?: number;
  receipt?: string;
  error?: string;
  branch?: string;
  session?: { label: string; url: string };
}

export interface WorkflowStateVariable {
  key: string;
  redactedValue: string;
  revision: number;
  lastWriter: string;
  lastWrittenAt: string;
}
export interface WorkflowExecution {
  id: string;
  workflowName: string;
  status: WorkflowRunStatus;
  trigger: string;
  startedAt: string; updatedAtMs?: number;
  finishedAt?: string;
  steps: WorkflowStep[];
  state: WorkflowStateVariable[];
  error?: string;
  inspectionLoading?: boolean;
  inspectionErrors?: { graph?: string; state?: string; list?: string };
}

export interface WorkflowOverview {
  definitions: WorkflowDefinitionSummary[];
  automations: WorkflowAutomation[];
  executions: WorkflowExecution[];
  activeRuns: WorkflowExecution[];
}
export type WorkflowStartReceipt = { run_id: string; status: WorkflowRunStatus };
export interface WorkflowClient {
  list(selectedRunId?: string): Promise<WorkflowOverview>;
  getDefinition(name: string): Promise<WorkflowDefinition>;
  createDefinition(input: { name: string; source: string }): Promise<WorkflowDefinition>;
  updateDefinition(name: string, input: { source: string; expectedRevision: number }): Promise<WorkflowDefinition>;
  deleteDefinition(name: string, expectedRevision: number): Promise<WorkflowDefinition>;
  setAutomationEnabled(id: string, input: { enabled: boolean; expectedRevision: number }): Promise<WorkflowAutomation>;
  run(name: string, args: unknown, requestKey?: string, onAccepted?: (receipt: WorkflowStartReceipt) => void): Promise<WorkflowExecution>;
  cancel(run: WorkflowExecution): Promise<WorkflowExecution>;
}
type ApiFailure = { error?: string; message?: string; admissionUnknown?: boolean };
type RuntimeDefinition = { name: string; source: string; revision: number; updated_at_ms: number };
type RuntimeAutomation = { automation_ref: string; workflow: string; enabled: boolean; revision: number; trigger: { cron?: string | null; webhook?: unknown; kind?: string; label?: string; resource?: WorkflowResourceTriggerState }; updated_at_ms: number; next_fire_at_ms?: number | null; diagnostic?: string | null };
type RuntimeRun = { id: string; state: WorkflowRunStatus; created_at_ms: number; updated_at_ms: number; metadata?: { workflow?: string } | null; error?: string | null };
type RuntimeNode = { id: string; kind: string; label?: string; operation?: string; status?: string; session?: { label: string; url: string }; native_session_id?: string; harness?: string; remote?: boolean }; type RuntimeState = { key: string; value: unknown; secret: boolean; redacted: boolean; revision: number; last_writer_run?: string | null; last_writer_at_ms: number };
const operationKind = (operation: string): WorkflowStepKind => ({ trigger: "trigger", agent: "agent", ask: "agent", "agent.ask": "agent", phase: "phase", wait: "wait", sleep: "wait", retry: "retry", fallback: "branch", branch: "branch", receipt: "receipt", deliver: "receipt", callback: "receipt", mcp: "receipt", code: "code" } as Record<string, WorkflowStepKind>)[operation] ?? "code";
const date = (value: number) => new Date(value).toISOString();
const definitionView = (value: RuntimeDefinition): WorkflowDefinition => ({ name: value.name, source: value.source, revision: value.revision, updatedAt: date(value.updated_at_ms) });
const resourceView = ({ mode, status, armedWaits, subscriptionState, target, uri, linkedRun }: WorkflowResourceTriggerState): WorkflowResourceTriggerState => ({
  mode, status, armedWaits, subscriptionState, target, uri,
  linkedRun: linkedRun ? { id: linkedRun.id, status: linkedRun.status } : undefined,
});
const automationView = (value: RuntimeAutomation): WorkflowAutomation => ({
  id: value.automation_ref, workflowName: value.workflow, enabled: value.enabled, revision: value.revision,
  trigger: value.trigger.resource
    ? { kind: "resource", label: value.trigger.label ?? value.trigger.resource.uri ?? "", resource: resourceView(value.trigger.resource) }
    : value.trigger.cron ? { kind: "cron", label: value.trigger.cron }
    : { kind: "webhook", label: typeof value.trigger.webhook === "string" ? value.trigger.webhook : JSON.stringify(value.trigger.webhook ?? {}) },
  updatedAt: date(value.updated_at_ms), nextRunAt: value.next_fire_at_ms == null ? undefined : date(value.next_fire_at_ms),
  diagnostic: value.diagnostic ?? undefined,
});
const runView = (value: RuntimeRun, nodes: RuntimeNode[] = [], state: RuntimeState[] = []): WorkflowExecution => ({
  id: value.id, workflowName: value.metadata?.workflow ?? "", status: value.state, trigger: "Manual / automation",
  startedAt: date(value.created_at_ms), updatedAtMs: value.updated_at_ms, finishedAt: ["completed", "failed", "cancelled", "interrupted"].includes(value.state) ? date(value.updated_at_ms) : undefined,
  error: value.error ?? undefined,
  steps: nodes.map((node) => ({ id: node.id, kind: operationKind(node.kind), label: node.kind, status: (["pending", "running", "waiting", "completed", "failed", "skipped"].includes(node.status ?? "") ? node.status : "unknown") as WorkflowStepStatus, session: node.session ?? (node.remote === false && node.harness && node.native_session_id ? { label: node.native_session_id, url: sessionUrl({ harness: node.harness, id: node.native_session_id }) } : undefined) })),
  state: state.map((item) => ({ key: item.key, redactedValue: item.secret || item.redacted || item.secret === undefined || item.redacted === undefined ? "••••••••" : JSON.stringify(item.value) ?? "null", revision: item.revision, lastWriter: item.last_writer_run ?? "—", lastWrittenAt: date(item.last_writer_at_ms) })),
});
export function createWorkflowClient(fetchImpl: typeof fetch = fetch): WorkflowClient {
  const request = async <T,>(path: string, init?: RequestInit): Promise<T> => {
    const response = await fetchImpl(path, {
      cache: "no-store",
      ...init,
      headers: { "content-type": "application/json", ...(init?.headers || {}) },
    });
    const body = await response.json().catch(() => undefined) as T | ApiFailure | undefined;
    if (!response.ok) {
      const failure = body as ApiFailure | undefined;
      throw Object.assign(new Error(failure?.message || failure?.error || `${response.status} ${response.statusText}`), { refused: response.status === 409 && failure?.admissionUnknown === false });
    }
    if (body === undefined) throw new Error("Workflow API returned an empty response");
    return body as T;
  };
  const requireAddressableName = (name: string): void => {
    if (name === "." || name === "..") throw new Error("workflow_name_not_addressable");
  };
  const definitionPath = (name: string) => {
    requireAddressableName(name);
    return "/api/workflows/" + encodeURIComponent(name);
  };

  return {
    list: async (selectedRunId) => {
      const [definitions, automations, runs] = await Promise.all([
        request<{ workflows: RuntimeDefinition[] }>("/api/workflows"),
        request<{ automations: RuntimeAutomation[] }>("/api/workflow-automations"),
        request<{ runs: RuntimeRun[] }>("/api/workflow-runs"),
      ]);
      const activeStates = ["queued", "running", "waiting", "cancelling"];
      const summaries = new Map(runs.runs.map((run) => [run.id, run]));
      if (runs.runs.length >= 100) {
        const activePages = await Promise.all(activeStates.map((state) =>
          request<{ runs: RuntimeRun[] }>(`/api/workflow-runs?state=${state}&limit=500`)));
        for (const { runs } of activePages) {
          for (const run of runs) summaries.set(run.id, run);
        }
      }
      const ordered = [...summaries.values()].sort((a, b) => (b.updated_at_ms ?? b.created_at_ms) - (a.updated_at_ms ?? a.created_at_ms));
      const selected = summaries.get(selectedRunId ?? "") ?? ordered.find((run) => activeStates.includes(run.state)) ?? ordered[0];
      const executions = await Promise.all(ordered.map(async (run) => {
        if (run.id !== selected?.id) return runView(run);
        const [graph, state] = await Promise.allSettled([
          request<{ graph: { nodes: RuntimeNode[] } }>(`/api/workflow-runs/${encodeURIComponent(run.id)}/graph`),
          Promise.resolve().then(() => run.metadata?.workflow
            ? request<{ state: RuntimeState[] }>(`${definitionPath(run.metadata.workflow)}/state`)
            : { state: [] }),
        ]);
        const view = runView(run, graph.status === "fulfilled" ? graph.value.graph.nodes : [], state.status === "fulfilled" ? state.value.state : []);
        const message = (reason: unknown) => reason instanceof Error ? reason.message : String(reason);
        view.inspectionErrors = {
          graph: graph.status === "rejected" ? message(graph.reason) : undefined,
          state: state.status === "rejected" ? message(state.reason) : undefined,
        };
        return view;
      }));
      const active = (run: WorkflowExecution) => activeStates.includes(run.status);
      return { definitions: definitions.workflows.map(definitionView), automations: automations.automations.map(automationView), executions: executions.filter((run) => !active(run)), activeRuns: executions.filter(active) };
    },
    getDefinition: async (name) => {
      const [definition, graph] = await Promise.all([
        request<{ workflow: RuntimeDefinition }>(definitionPath(name)),
        request<{ graph: { revision: number; nodes: RuntimeNode[] } }>(`${definitionPath(name)}/graph`).then(value => ({ value }), error => ({ error: error instanceof Error ? error.message : "Graph unavailable" })),
      ]);
      if ("error" in graph) return { ...definitionView(definition.workflow), graphError: graph.error };
      if (graph.value.graph.revision !== definition.workflow.revision) return { ...definitionView(definition.workflow), graphError: "Graph revision does not match definition" };
      return { ...definitionView(definition.workflow), graph: graph.value.graph.nodes.map((node) => ({ id: node.id, kind: operationKind(node.operation ?? node.kind), label: node.label ?? node.operation ?? node.kind, status: "unknown" })) };
    },
    createDefinition: async (input) => {
      requireAddressableName(input.name);
      return definitionView((await request<{ workflow: RuntimeDefinition }>("/api/workflows", {
        method: "POST",
        body: JSON.stringify(input),
      })).workflow);
    },
    updateDefinition: async (name, input) => definitionView((await request<{ workflow: RuntimeDefinition }>(definitionPath(name), {
      method: "PUT",
      body: JSON.stringify(input),
    })).workflow),
    deleteDefinition: async (name, expectedRevision) => {
      return definitionView((await request<{ workflow: RuntimeDefinition }>(`${definitionPath(name)}?revision=${expectedRevision}`, {
        method: "DELETE",
      })).workflow);
    },
    setAutomationEnabled: async (id, input) => automationView((await request<{ automation: RuntimeAutomation }>(
      `/api/workflow-automations/${encodeURIComponent(id)}`,
      { method: "PATCH", body: JSON.stringify({ enabled: input.enabled, revision: input.expectedRevision }) },
    )).automation),
    cancel: async (execution) => {
      requireAddressableName(execution.id);
      const {run} = await request<{run: RuntimeRun}>(`/api/workflow-runs/${encodeURIComponent(execution.id)}/cancel`, {method:"POST"});
      if (run?.id !== execution.id || run.metadata?.workflow !== execution.workflowName || !["cancelling","completed","failed","cancelled","interrupted"].includes(run.state) || !Number.isSafeInteger(run.updated_at_ms) || !Number.isSafeInteger(run.created_at_ms)) throw new Error("Не удалось подтвердить квитанцию отмены");
      return runView(run);
    },
    run: async (name, args, requestKey, onAccepted) => {
      const started = await request<WorkflowStartReceipt>(`${definitionPath(name)}/runs`, {
      method: "POST",
      body: JSON.stringify({ args, requestKey }),
      });
      if (typeof started?.run_id !== "string" || !started.run_id.trim() || [".", ".."].includes(started.run_id) || !["queued", "running", "waiting", "cancelling", "completed", "failed", "cancelled", "interrupted"].includes(started.status)) throw new Error("Не удалось подтвердить квитанцию запуска");
      onAccepted?.({ run_id: started.run_id, status: started.status });
      const current = await request<{ run: RuntimeRun }>(`/api/workflow-runs/${encodeURIComponent(started.run_id)}`);
      if (current.run.id !== started.run_id || current.run.metadata?.workflow && current.run.metadata.workflow !== name) throw new Error("Получены сведения о другом запуске");
      return runView(current.run);
    },
  };
}
