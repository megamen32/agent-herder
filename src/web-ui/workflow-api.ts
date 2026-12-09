export type WorkflowRunStatus = "queued" | "running" | "waiting" | "completed" | "failed" | "cancelled";
export type WorkflowStepStatus = "pending" | "running" | "waiting" | "completed" | "failed" | "skipped" | "unknown";
export type WorkflowStepKind = "trigger" | "phase" | "agent" | "branch" | "wait" | "retry" | "receipt" | "code";

export interface WorkflowDefinitionSummary {
  name: string;
  revision: number;
  updatedAt: string;
}

export interface WorkflowDefinition extends WorkflowDefinitionSummary {
  source: string;
}

export type WorkflowResourceTriggerMode = "push" | "polling";
export type WorkflowResourceTriggerStatus = "push" | "polling" | "offline" | "unsupported" | "unauthorized";
export type WorkflowResourceSubscriptionState = "subscribed" | "polling" | "offline" | "unsupported" | "unauthorized";

/** Presentation contract only. Subscription transport stays owned by the backend integration. */
export interface WorkflowResourceTriggerState {
  mode: WorkflowResourceTriggerMode;
  status: WorkflowResourceTriggerStatus;
  armedWaits: number;
  subscriptionState: WorkflowResourceSubscriptionState;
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
  startedAt: string;
  finishedAt?: string;
  steps: WorkflowStep[];
  state: WorkflowStateVariable[];
  error?: string;
}

export interface WorkflowOverview {
  definitions: WorkflowDefinitionSummary[];
  automations: WorkflowAutomation[];
  executions: WorkflowExecution[];
  activeRuns: WorkflowExecution[];
}

export interface WorkflowClient {
  list(): Promise<WorkflowOverview>;
  getDefinition(name: string): Promise<WorkflowDefinition>;
  createDefinition(input: { name: string; source: string }): Promise<WorkflowDefinition>;
  updateDefinition(name: string, input: { source: string; expectedRevision: number }): Promise<WorkflowDefinition>;
  deleteDefinition(name: string, expectedRevision: number): Promise<void>;
  setAutomationEnabled(id: string, input: { enabled: boolean; expectedRevision: number }): Promise<WorkflowAutomation>;
  run(name: string, args: unknown): Promise<WorkflowExecution>;
}

type ApiFailure = { error?: string };

export function createWorkflowClient(fetchImpl: typeof fetch = fetch): WorkflowClient {
  const request = async <T,>(path: string, init?: RequestInit): Promise<T> => {
    const response = await fetchImpl(path, {
      cache: "no-store",
      ...init,
      headers: { "content-type": "application/json", ...(init?.headers || {}) },
    });
    const body = await response.json().catch(() => undefined) as T | ApiFailure | undefined;
    if (!response.ok) throw new Error((body as ApiFailure | undefined)?.error || `${response.status} ${response.statusText}`);
    if (body === undefined) throw new Error("Workflow API returned an empty response");
    return body as T;
  };
  const definitionPath = (name: string) => `/api/workflows/${encodeURIComponent(name)}`;

  return {
    list: () => request<WorkflowOverview>("/api/workflows"),
    getDefinition: async (name) => (await request<{ definition: WorkflowDefinition }>(definitionPath(name))).definition,
    createDefinition: async (input) => (await request<{ definition: WorkflowDefinition }>("/api/workflows", {
      method: "POST",
      body: JSON.stringify(input),
    })).definition,
    updateDefinition: async (name, input) => (await request<{ definition: WorkflowDefinition }>(definitionPath(name), {
      method: "PUT",
      body: JSON.stringify(input),
    })).definition,
    deleteDefinition: async (name, expectedRevision) => {
      await request<{ deleted: true }>(definitionPath(name), {
        method: "DELETE",
        body: JSON.stringify({ expectedRevision }),
      });
    },
    setAutomationEnabled: async (id, input) => (await request<{ automation: WorkflowAutomation }>(
      `/api/workflow-automations/${encodeURIComponent(id)}`,
      { method: "PATCH", body: JSON.stringify(input) },
    )).automation,
    run: async (name, args) => (await request<{ execution: WorkflowExecution }>(`${definitionPath(name)}/runs`, {
      method: "POST",
      body: JSON.stringify({ args }),
    })).execution,
  };
}
